#![deny(warnings)]
#![warn(clippy::pedantic)]
#![warn(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::missing_errors_doc
)]

//! Explicit boundary for the semantic (Oxigraph) and operational (`HelixDB`)
//! knowledge stores.

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

pub type KnowledgeId = Uuid;
pub type Result<T> = std::result::Result<T, KnowledgeError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StoreRole {
    SemanticGraph,
    OperationalGraph,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectionMetadata {
    pub version: String,
    pub source: String,
    pub content_hash: String,
    pub projected_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectedFact {
    pub id: KnowledgeId,
    pub subject: String,
    pub predicate: String,
    pub object: String,
    pub metadata: ProjectionMetadata,
}

impl ProjectedFact {
    /// # Errors
    ///
    /// Returns an error when a required fact field is empty.
    pub fn validate(&self) -> Result<()> {
        if self.subject.trim().is_empty()
            || self.predicate.trim().is_empty()
            || self.object.trim().is_empty()
        {
            return Err(KnowledgeError::InvalidFact(
                "subject, predicate, and object are required".to_string(),
            ));
        }
        if self.metadata.version.trim().is_empty()
            || self.metadata.source.trim().is_empty()
            || self.metadata.content_hash.trim().is_empty()
        {
            return Err(KnowledgeError::InvalidFact(
                "projection version, source, and content hash are required".to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum KnowledgeError {
    #[error("invalid fact: {0}")]
    InvalidFact(String),
    #[error("query is not supported by this backend: {0:?}")]
    QueryUnsupported(StoreRole),
    #[error("backend error: {0}")]
    Backend(String),
    #[error("projection failed after the first store committed: {0}")]
    PartialProjection(String),
}

#[async_trait::async_trait]
pub trait KnowledgeStore: Send + Sync {
    fn role(&self) -> StoreRole;
    async fn put_fact(&self, fact: &ProjectedFact) -> Result<()>;
    async fn get_fact(&self, id: &KnowledgeId) -> Result<Option<ProjectedFact>>;
    async fn query(&self, query: &str) -> Result<Vec<ProjectedFact>>;
}

pub mod helixdb_backend;
pub mod oxigraph_backend;
pub mod projection;
