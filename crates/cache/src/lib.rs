use dashmap::DashMap;
use std::sync::Arc;
use thiserror::Error;

/// Cache tier levels from fastest/most local to slowest/most distributed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum CacheTier {
    L0 = 0,
    L1 = 1,
    L2 = 2,
    L3 = 3,
    L4 = 4,
    L5 = 5,
}

/// Canonical cache key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct CacheKey {
    pub namespace: String,
    pub key: String,
}

impl CacheKey {
    pub fn new(namespace: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            namespace: namespace.into(),
            key: key.into(),
        }
    }
}

impl std::fmt::Display for CacheKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.namespace, self.key)
    }
}

/// Typed cache errors.
#[derive(Debug, Error)]
pub enum CacheError {
    #[error("key not found: {0}")]
    NotFound(CacheKey),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("internal error: {0}")]
    Internal(String),
}

/// Cache entry with tier and expiry metadata.
#[derive(Debug, Clone)]
pub struct CacheEntry<V> {
    pub value: V,
    pub tier: CacheTier,
    pub ttl_seconds: Option<u64>,
}

/// Cache trait supporting L0-L5 tiers.
#[async_trait::async_trait]
pub trait Cache: Send + Sync + 'static {
    type Value: Send + Sync + 'static;

    async fn get(&self, key: &CacheKey, tier: CacheTier)
    -> Result<Option<Self::Value>, CacheError>;

    async fn set(
        &self,
        key: CacheKey,
        value: Self::Value,
        tier: CacheTier,
        ttl_seconds: Option<u64>,
    ) -> Result<(), CacheError>;

    async fn delete(&self, key: &CacheKey, tier: CacheTier) -> Result<(), CacheError>;

    async fn delete_prefix(&self, prefix: &str) -> Result<u64, CacheError>;

    async fn clear(&self, tier: Option<CacheTier>) -> Result<(), CacheError>;
}

/// In-memory cache implementation for testing.
#[derive(Debug, Default)]
pub struct InMemoryCache<V> {
    tiers: Arc<DashMap<(CacheKey, CacheTier), CacheEntry<V>>>,
}

impl<V> InMemoryCache<V> {
    pub fn new() -> Self {
        Self {
            tiers: Arc::new(DashMap::new()),
        }
    }
}

#[async_trait::async_trait]
impl<V> Cache for InMemoryCache<V>
where
    V: Send + Sync + Clone + serde::Serialize + serde::de::DeserializeOwned + 'static,
{
    type Value = V;

    async fn get(
        &self,
        key: &CacheKey,
        tier: CacheTier,
    ) -> Result<Option<Self::Value>, CacheError> {
        Ok(self
            .tiers
            .get(&(key.clone(), tier))
            .map(|entry| entry.value.clone()))
    }

    async fn set(
        &self,
        key: CacheKey,
        value: Self::Value,
        tier: CacheTier,
        ttl_seconds: Option<u64>,
    ) -> Result<(), CacheError> {
        self.tiers.insert(
            (key, tier),
            CacheEntry {
                value,
                tier,
                ttl_seconds,
            },
        );
        Ok(())
    }

    async fn delete(&self, key: &CacheKey, tier: CacheTier) -> Result<(), CacheError> {
        self.tiers.remove(&(key.clone(), tier));
        Ok(())
    }

    async fn delete_prefix(&self, prefix: &str) -> Result<u64, CacheError> {
        let keys_to_remove: Vec<(CacheKey, CacheTier)> = self
            .tiers
            .iter()
            .filter(|entry| {
                entry.key().0.namespace.starts_with(prefix) || entry.key().0.key.starts_with(prefix)
            })
            .map(|entry| entry.key().clone())
            .collect();
        for key in &keys_to_remove {
            self.tiers.remove(key);
        }
        Ok(keys_to_remove.len() as u64)
    }

    async fn clear(&self, _tier: Option<CacheTier>) -> Result<(), CacheError> {
        self.tiers.clear();
        Ok(())
    }
}

use async_trait::async_trait;
use daf_six::{DafCache, DafCacheExt, DafCacheValue};

/// Adapter over the native `daf_six::DafCache` (a `thesix::CacheManager`
/// L0..L5 ladder) implementing `theligi_cache::Cache`.
///
/// Migration notes (daf-cache retirement, 2026-12-31):
/// - The retired `daf_cache::HierarchicalCache` took one backend per tier and
///   routed each operation to the named tier. The thesix manager owns the
///   ladder: placement is decided by its `StrictPolicy`, so the `tier`
///   argument of the theLiGI `Cache` trait is accepted as an advisory hint
///   and no longer selects a backend. Hierarchy behaviour belongs to thesix;
///   daf-six owns no hierarchy backends.
/// - Values are stored as `DafCacheValue::Plain` (JSON bytes): the old
///   `Arc<dyn Any>` downcast contract is replaced by serde round-trip, so
///   `V` is now bounded by `Serialize + DeserializeOwned` instead of `Any`.
/// - The thesix surface has no `delete_prefix`/`clear` (invalidation there
///   is generation-based). This wrapper tracks the keys it wrote and serves
///   both operations over that instance-local index, matching the scope the
///   retired per-instance caches had.
#[derive(Clone)]
pub struct SixCacheWrapper<V> {
    inner: Arc<DafCache>,
    keys: Arc<DashMap<String, ()>>,
    _marker: std::marker::PhantomData<V>,
}

impl<V> std::fmt::Debug for SixCacheWrapper<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `thesix::CacheManager` is not `Debug`; report the tracked-key count.
        f.debug_struct("SixCacheWrapper")
            .field("tracked_keys", &self.keys.len())
            .finish_non_exhaustive()
    }
}

/// Backwards-compatible name for [`SixCacheWrapper`]; the hierarchy now
/// lives inside the thesix manager rather than in this adapter.
pub type HierarchicalCacheWrapper<V> = SixCacheWrapper<V>;

impl<V> SixCacheWrapper<V> {
    #[must_use]
    pub fn new(inner: Arc<DafCache>) -> Self {
        Self {
            inner,
            keys: Arc::new(DashMap::new()),
            _marker: std::marker::PhantomData,
        }
    }

    /// Wrap a freshly built native thesix ladder (`daf_six::native_cache`).
    #[must_use]
    pub fn new_native() -> Self {
        Self::new(daf_six::native_cache())
    }

    #[must_use]
    pub fn inner(&self) -> &Arc<DafCache> {
        &self.inner
    }
}

#[async_trait]
impl<V> Cache for SixCacheWrapper<V>
where
    V: Send + Sync + Clone + serde::Serialize + serde::de::DeserializeOwned + 'static,
{
    type Value = V;

    async fn get(
        &self,
        key: &CacheKey,
        _tier: CacheTier,
    ) -> Result<Option<Self::Value>, CacheError> {
        let key_str = format!("{}:{}", key.namespace, key.key);
        match self.inner.daf_get(&key_str).await? {
            Some(DafCacheValue::Plain(bytes)) => {
                Ok(Some(serde_json::from_slice(&bytes).map_err(|e| {
                    CacheError::Internal(format!(
                        "type mismatch in cache; expected {} ({e})",
                        std::any::type_name::<V>()
                    ))
                })?))
            }
            Some(_) => Err(CacheError::Internal(format!(
                "type mismatch in cache; expected {} (non-Plain daf cache value)",
                std::any::type_name::<V>()
            ))),
            None => Ok(None),
        }
    }

    async fn set(
        &self,
        key: CacheKey,
        value: Self::Value,
        _tier: CacheTier,
        _ttl_seconds: Option<u64>,
    ) -> Result<(), CacheError> {
        let key_str = format!("{}:{}", key.namespace, key.key);
        let bytes = serde_json::to_vec(&value)?;
        self.inner
            .daf_set(&key_str, DafCacheValue::Plain(bytes))
            .await?;
        self.keys.insert(key_str, ());
        Ok(())
    }

    async fn delete(&self, key: &CacheKey, _tier: CacheTier) -> Result<(), CacheError> {
        let key_str = format!("{}:{}", key.namespace, key.key);
        self.inner.daf_remove(&key_str).await?;
        self.keys.remove(&key_str);
        Ok(())
    }

    async fn delete_prefix(&self, prefix: &str) -> Result<u64, CacheError> {
        let matching: Vec<String> = self
            .keys
            .iter()
            .filter(|entry| entry.key().starts_with(prefix))
            .map(|entry| entry.key().clone())
            .collect();
        let mut removed = 0u64;
        for key_str in &matching {
            self.inner.daf_remove(key_str).await?;
            self.keys.remove(key_str);
            removed += 1;
        }
        Ok(removed)
    }

    async fn clear(&self, _tier: Option<CacheTier>) -> Result<(), CacheError> {
        let all: Vec<String> = self.keys.iter().map(|entry| entry.key().clone()).collect();
        for key_str in &all {
            self.inner.daf_remove(key_str).await?;
            self.keys.remove(key_str);
        }
        Ok(())
    }
}

impl From<daf_six::CacheError> for CacheError {
    fn from(e: daf_six::CacheError) -> Self {
        CacheError::Internal(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn set_and_get() {
        let cache = InMemoryCache::new();
        let key = CacheKey::new("ns", "key");
        cache
            .set(key.clone(), "value".to_string(), CacheTier::L1, None)
            .await
            .unwrap();
        let result: Option<String> = cache.get(&key, CacheTier::L1).await.unwrap();
        assert_eq!(result, Some("value".to_string()));
    }

    #[tokio::test]
    async fn get_miss() {
        let cache = InMemoryCache::<String>::new();
        let key = CacheKey::new("ns", "missing");
        let result: Option<String> = cache.get(&key, CacheTier::L1).await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn delete_entry() {
        let cache = InMemoryCache::new();
        let key = CacheKey::new("ns", "key");
        cache
            .set(key.clone(), "value".to_string(), CacheTier::L1, None)
            .await
            .unwrap();
        cache.delete(&key, CacheTier::L1).await.unwrap();
        let result: Option<String> = cache.get(&key, CacheTier::L1).await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn delete_prefix() {
        let cache = InMemoryCache::new();
        cache
            .set(CacheKey::new("ns", "a:1"), 1i32, CacheTier::L1, None)
            .await
            .unwrap();
        cache
            .set(CacheKey::new("ns", "a:2"), 2i32, CacheTier::L1, None)
            .await
            .unwrap();
        cache
            .set(CacheKey::new("ns", "b:1"), 3i32, CacheTier::L1, None)
            .await
            .unwrap();
        let deleted = cache.delete_prefix("a:").await.unwrap();
        assert_eq!(deleted, 2);
    }

    #[tokio::test]
    async fn six_wrapper_set_get_round_trip() {
        let cache = SixCacheWrapper::<String>::new_native();
        let key = CacheKey::new("ns", "key");
        cache
            .set(key.clone(), "value".to_string(), CacheTier::L1, None)
            .await
            .unwrap();
        let result: Option<String> = cache.get(&key, CacheTier::L1).await.unwrap();
        assert_eq!(result, Some("value".to_string()));
    }

    #[tokio::test]
    async fn six_wrapper_delete_and_prefix() {
        let cache = SixCacheWrapper::<i32>::new_native();
        cache
            .set(CacheKey::new("ns", "a:1"), 1, CacheTier::L1, None)
            .await
            .unwrap();
        cache
            .set(CacheKey::new("ns", "a:2"), 2, CacheTier::L1, None)
            .await
            .unwrap();
        cache
            .set(CacheKey::new("ns", "b:1"), 3, CacheTier::L1, None)
            .await
            .unwrap();
        let deleted = cache.delete_prefix("ns:a:").await.unwrap();
        assert_eq!(deleted, 2);
        let result: Option<i32> = cache
            .get(&CacheKey::new("ns", "b:1"), CacheTier::L1)
            .await
            .unwrap();
        assert_eq!(result, Some(3));
        cache
            .delete(&CacheKey::new("ns", "b:1"), CacheTier::L1)
            .await
            .unwrap();
        let result: Option<i32> = cache
            .get(&CacheKey::new("ns", "b:1"), CacheTier::L1)
            .await
            .unwrap();
        assert!(result.is_none());
    }
}
