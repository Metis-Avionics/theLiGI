//! theligi-linkedin: LinkedIn adapter.

use theligi_platform::{Content, Identity, Platform, PlatformError, PlatformResult};
use thiserror::Error;
use uuid::Uuid;

/// LinkedIn-specific errors.
#[derive(Error, Debug)]
pub enum LinkedInError {
    #[error("platform error: {0}")]
    Platform(#[from] PlatformError),
    #[error("LinkedIn API error: {0}")]
    Api(String),
}

pub type Result<T> = std::result::Result<T, LinkedInError>;

/// Stub LinkedIn adapter.
pub struct LinkedInAdapter;

#[async_trait::async_trait]
impl Platform for LinkedInAdapter {
    async fn authenticate(&self) -> PlatformResult<()> {
        Ok(())
    }

    async fn resolve_identity(&self) -> PlatformResult<Identity> {
        Err(PlatformError::NotFound(
            "LinkedIn identity provider is not configured".into(),
        ))
    }

    async fn publish(&self, _content: &Content) -> PlatformResult<Uuid> {
        Err(PlatformError::Publish(
            "LinkedIn publisher is not configured".into(),
        ))
    }

    async fn schedule(
        &self,
        _content: &Content,
        _when: chrono::DateTime<chrono::Utc>,
    ) -> PlatformResult<Uuid> {
        Err(PlatformError::Schedule(
            "LinkedIn scheduler is not configured".into(),
        ))
    }

    async fn delete(&self, _content_id: Uuid) -> PlatformResult<()> {
        Err(PlatformError::Delete(
            "LinkedIn deleter is not configured".into(),
        ))
    }

    async fn fetch_content(&self, _content_id: Uuid) -> PlatformResult<String> {
        Err(PlatformError::Fetch(
            "LinkedIn content reader is not configured".into(),
        ))
    }

    async fn fetch_interactions(&self, _content_id: Uuid) -> PlatformResult<Vec<String>> {
        Err(PlatformError::Fetch(
            "LinkedIn interaction reader is not configured".into(),
        ))
    }

    async fn fetch_metrics(
        &self,
        _content_id: Uuid,
    ) -> PlatformResult<std::collections::HashMap<String, f64>> {
        Err(PlatformError::Fetch(
            "LinkedIn metrics reader is not configured".into(),
        ))
    }
}
