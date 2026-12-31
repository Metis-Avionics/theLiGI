//! theligi-x: X/Twitter adapter.

use theligi_platform::{Content, Identity, Platform, PlatformError};
use thiserror::Error;
use uuid::Uuid;

type PlatformResult<T> = std::result::Result<T, PlatformError>;

/// X/Twitter-specific errors.
#[derive(Error, Debug)]
pub enum XError {
    #[error("platform error: {0}")]
    Platform(#[from] PlatformError),
    #[error("X API error: {0}")]
    Api(String),
}

pub type Result<T> = std::result::Result<T, XError>;

/// X/Twitter adapter; unsupported operations fail explicitly until configured.
pub struct XAdapter;

#[async_trait::async_trait]
impl Platform for XAdapter {
    async fn authenticate(&self) -> PlatformResult<()> {
        // Fail-closed (2026-12-19 scaffold audit): no X credentials or
        // client are configured in this adapter, so authentication must
        // refuse. The previous `Ok(())` reported an authenticated session
        // that did not exist — a fail-open hole for any caller gating work
        // on `authenticate()`. Matches every other operation in this stub,
        // which already returns a typed not-configured error.
        Err(PlatformError::Authentication(
            "X authentication is not configured".into(),
        ))
    }

    async fn resolve_identity(&self) -> PlatformResult<Identity> {
        Err(PlatformError::NotFound(
            "X identity provider is not configured".into(),
        ))
    }

    async fn publish(&self, _content: &Content) -> PlatformResult<Uuid> {
        Err(PlatformError::Publish(
            "X publisher is not configured".into(),
        ))
    }

    async fn schedule(
        &self,
        _content: &Content,
        _when: chrono::DateTime<chrono::Utc>,
    ) -> PlatformResult<Uuid> {
        Err(PlatformError::Schedule(
            "X scheduler is not configured".into(),
        ))
    }

    async fn delete(&self, _content_id: Uuid) -> PlatformResult<()> {
        Err(PlatformError::Delete("X deleter is not configured".into()))
    }

    async fn fetch_content(&self, _content_id: Uuid) -> PlatformResult<String> {
        Err(PlatformError::Fetch(
            "X content reader is not configured".into(),
        ))
    }

    async fn fetch_interactions(&self, _content_id: Uuid) -> PlatformResult<Vec<String>> {
        Err(PlatformError::Fetch(
            "X interaction reader is not configured".into(),
        ))
    }

    async fn fetch_metrics(
        &self,
        _content_id: Uuid,
    ) -> PlatformResult<std::collections::HashMap<String, f64>> {
        Err(PlatformError::Fetch(
            "X metrics reader is not configured".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn authenticate_refuses_when_not_configured() {
        let result = XAdapter.authenticate().await;
        assert!(
            matches!(result, Err(PlatformError::Authentication(_))),
            "unconfigured adapter must not report an authenticated session"
        );
    }
}
