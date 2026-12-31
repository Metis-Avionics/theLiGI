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

/// Encode a `CacheKey` at a `CacheTier` into the canonical theSix cache string.
///
/// Tier separation is preserved by encoding the tier into the key space,
/// matching the previous per-tier routing behavior exactly.
fn cache_key_string(key: &CacheKey, tier: CacheTier) -> String {
    format!("{}:{}@{}", key.namespace, key.key, tier as u8)
}

/// Adapter that wraps the theSix-native DAF cache ladder (`daf-six::DafCache`
/// = `thesix::CacheManager<String, DafCacheValue, thesix::StrictPolicy>`) and
/// implements [`Cache`].
///
/// Invalidation authority is generation-based (`daf_invalidate` /
/// `daf_bump_generation`); theSix has no `delete_prefix`/`clear` surface, so
/// the wrapper keeps a local key index to enumerate prefix matches for the
/// theLiGI `Cache` contract. Values ride `DafCacheValue::Plain` (JSON bytes) —
/// the unsigned, non-sensitive projection; PQC `Signed`/`Sealed` projections
/// activate when a keyring is configured (see `daf-six`, `daf-crypto`).
#[derive(Clone)]
pub struct HierarchicalCacheWrapper<V> {
    inner: std::sync::Arc<DafCache>,
    keys: std::sync::Arc<DashMap<(String, String), ()>>,
    _marker: std::marker::PhantomData<V>,
}

impl<V> std::fmt::Debug for HierarchicalCacheWrapper<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never renders cache contents or keys, only the tracked-key count.
        f.debug_struct("HierarchicalCacheWrapper")
            .field("tracked_keys", &self.keys.len())
            .finish()
    }
}

impl<V> HierarchicalCacheWrapper<V> {
    /// Wrap an existing theSix-native DAF cache ladder.
    #[must_use]
    pub fn new(inner: std::sync::Arc<DafCache>) -> Self {
        Self {
            inner,
            keys: std::sync::Arc::new(DashMap::new()),
            _marker: std::marker::PhantomData,
        }
    }

    /// Access the wrapped theSix-native ladder.
    #[must_use]
    pub fn inner(&self) -> &std::sync::Arc<DafCache> {
        &self.inner
    }
}

#[async_trait]
impl<V> Cache for HierarchicalCacheWrapper<V>
where
    V: Send + Sync + Clone + serde::Serialize + serde::de::DeserializeOwned + 'static,
{
    type Value = V;

    async fn get(
        &self,
        key: &CacheKey,
        tier: CacheTier,
    ) -> Result<Option<Self::Value>, CacheError> {
        let key_str = cache_key_string(key, tier);
        match self.inner.daf_get(&key_str).await? {
            Some(DafCacheValue::Plain(bytes)) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Some(_) => Err(CacheError::Internal(
                "cache value is not an unsigned plain projection".to_string(),
            )),
            None => Ok(None),
        }
    }

    async fn set(
        &self,
        key: CacheKey,
        value: Self::Value,
        tier: CacheTier,
        _ttl_seconds: Option<u64>,
    ) -> Result<(), CacheError> {
        let key_str = cache_key_string(&key, tier);
        let bytes = serde_json::to_vec(&value)?;
        self.inner
            .daf_set(&key_str, DafCacheValue::Plain(bytes))
            .await?;
        self.keys.insert((key.namespace, key.key), ());
        Ok(())
    }

    async fn delete(&self, key: &CacheKey, tier: CacheTier) -> Result<(), CacheError> {
        let key_str = cache_key_string(key, tier);
        if self.inner.daf_get(&key_str).await?.is_some() {
            self.inner.daf_remove(&key_str).await?;
        }
        self.keys.remove(&(key.namespace.clone(), key.key.clone()));
        Ok(())
    }

    async fn delete_prefix(&self, prefix: &str) -> Result<u64, CacheError> {
        let matches: Vec<(String, String)> = self
            .keys
            .iter()
            .filter(|entry| entry.key().0.starts_with(prefix) || entry.key().1.starts_with(prefix))
            .map(|entry| entry.key().clone())
            .collect();
        // Prefix deletion is tier-agnostic in the theLiGI contract; every
        // tracked tier encoding of a matching key is invalidated.
        for (namespace, key) in &matches {
            for tier in [
                CacheTier::L0,
                CacheTier::L1,
                CacheTier::L2,
                CacheTier::L3,
                CacheTier::L4,
                CacheTier::L5,
            ] {
                let key_str = cache_key_string(&CacheKey::new(namespace, key), tier);
                if self.inner.daf_get(&key_str).await?.is_some() {
                    self.inner.daf_remove(&key_str).await?;
                }
            }
            self.keys.remove(&(namespace.clone(), key.clone()));
        }
        Ok(matches.len() as u64)
    }

    async fn clear(&self, _tier: Option<CacheTier>) -> Result<(), CacheError> {
        let all: Vec<(String, String)> =
            self.keys.iter().map(|entry| entry.key().clone()).collect();
        for (namespace, key) in &all {
            for tier in [
                CacheTier::L0,
                CacheTier::L1,
                CacheTier::L2,
                CacheTier::L3,
                CacheTier::L4,
                CacheTier::L5,
            ] {
                let key_str = cache_key_string(&CacheKey::new(namespace, key), tier);
                if self.inner.daf_get(&key_str).await?.is_some() {
                    self.inner.daf_remove(&key_str).await?;
                }
            }
            self.keys.remove(&(namespace.clone(), key.clone()));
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
    async fn hierarchical_wrapper_set_get_round_trip() {
        let cache = HierarchicalCacheWrapper::<String>::new(daf_six::native_cache());
        let key = CacheKey::new("ns", "key");
        cache
            .set(key.clone(), "value".to_string(), CacheTier::L1, None)
            .await
            .unwrap();
        let result: Option<String> = cache.get(&key, CacheTier::L1).await.unwrap();
        assert_eq!(result, Some("value".to_string()));
    }

    #[tokio::test]
    async fn hierarchical_wrapper_generation_is_authority() {
        let cache = HierarchicalCacheWrapper::<String>::new(daf_six::native_cache());
        let key_str = cache_key_string(&CacheKey::new("ns", "gen"), CacheTier::L1);
        let initial = cache.inner().daf_generation(&key_str).await.unwrap();
        cache
            .set(
                CacheKey::new("ns", "gen"),
                "v".to_string(),
                CacheTier::L1,
                None,
            )
            .await
            .unwrap();
        let bumped = cache.inner().daf_bump_generation(&key_str).await.unwrap();
        match (initial, bumped) {
            (daf_six::Generation::Missing, daf_six::Generation::Valid(_))
            | (daf_six::Generation::Valid(_), daf_six::Generation::Valid(_)) => {}
            other => panic!("unexpected generation transition: {other:?}"),
        }
    }
}
