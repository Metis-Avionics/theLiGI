//! theligi-instagram: Instagram adapter.

use theligi_platform::{Content, Identity, Platform, PlatformError, PlatformResult};
use thiserror::Error;
use uuid::Uuid;

/// Instagram-specific errors.
#[derive(Error, Debug)]
pub enum InstagramError {
    #[error("platform error: {0}")]
    Platform(#[from] PlatformError),
    #[error("Instagram API error: {0}")]
    Api(String),
}

pub type Result<T> = std::result::Result<T, InstagramError>;

/// Stub Instagram adapter.
pub struct InstagramAdapter;

#[async_trait::async_trait]
impl Platform for InstagramAdapter {
    async fn authenticate(&self) -> PlatformResult<()> {
        Ok(())
    }

    async fn resolve_identity(&self) -> PlatformResult<Identity> {
        Err(PlatformError::NotFound(
            "Instagram identity provider is not configured".into(),
        ))
    }

    async fn publish(&self, _content: &Content) -> PlatformResult<Uuid> {
        Err(PlatformError::Publish(
            "Instagram publisher is not configured".into(),
        ))
    }

    async fn schedule(
        &self,
        _content: &Content,
        _when: chrono::DateTime<chrono::Utc>,
    ) -> PlatformResult<Uuid> {
        Err(PlatformError::Schedule(
            "Instagram scheduler is not configured".into(),
        ))
    }

    async fn delete(&self, _content_id: Uuid) -> PlatformResult<()> {
        Err(PlatformError::Delete(
            "Instagram deleter is not configured".into(),
        ))
    }

    async fn fetch_content(&self, _content_id: Uuid) -> PlatformResult<String> {
        Err(PlatformError::Fetch(
            "Instagram content reader is not configured".into(),
        ))
    }

    async fn fetch_interactions(&self, _content_id: Uuid) -> PlatformResult<Vec<String>> {
        Err(PlatformError::Fetch(
            "Instagram interaction reader is not configured".into(),
        ))
    }

    async fn fetch_metrics(
        &self,
        _content_id: Uuid,
    ) -> PlatformResult<std::collections::HashMap<String, f64>> {
        Err(PlatformError::Fetch(
            "Instagram metrics reader is not configured".into(),
        ))
    }
}
