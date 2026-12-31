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

/// Instagram adapter; every operation fails closed until configured.
pub struct InstagramAdapter;

#[async_trait::async_trait]
impl Platform for InstagramAdapter {
    async fn authenticate(&self) -> PlatformResult<()> {
        // Fail-closed (2026-12-19 scaffold audit): no Instagram credentials or
        // client are configured in this adapter, so authentication must
        // refuse. The previous `Ok(())` reported an authenticated session
        // that did not exist — a fail-open hole for any caller gating work
        // on `authenticate()`. Matches every other operation in this stub,
        // which already returns a typed not-configured error.
        Err(PlatformError::Authentication(
            "Instagram authentication is not configured".into(),
        ))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn authenticate_refuses_when_not_configured() {
        let result = InstagramAdapter.authenticate().await;
        assert!(
            matches!(result, Err(PlatformError::Authentication(_))),
            "unconfigured adapter must not report an authenticated session"
        );
    }
}
