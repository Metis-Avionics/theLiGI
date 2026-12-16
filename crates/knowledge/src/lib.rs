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
//!
//! The semantic side is the real RDF/SPARQL authority plus the theSix-backed
//! durability ladder (`oxigraph_real`); the operational side is the documented
//! `DashMap` stand-in (`helixdb_backend`).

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

/// Maximum length of each fact field string (`subject`, `predicate`, `object`).
///
/// Generous for real exports but fail-closed: an unbounded field lets a
/// pathological query row project megabyte-plus strings into the graph, the
/// ladder, and the result cache. Enforced per field by
/// [`ProjectedFact::validate`] (bytes, not `char`s).
pub const MAX_FACT_LENGTHS: usize = 65_536;

/// The subject prefix the RDF projection envelope reserves for itself
/// (`tag:theligi:subject/<encoded subject>`; see
/// `crate::oxigraph_real::vocabulary::SUBJECT_NS`, which aliases this
/// constant).
///
/// A fact whose subject itself starts with this prefix is rejected by
/// [`ProjectedFact::validate`]: the backend would pass such a subject through
/// verbatim, and a later query row would strip-and-percent-decode the tail,
/// silently mutating the subject value. Free-form subjects are re-rooted under
/// this prefix automatically, so verbatim use is never needed.
pub const RESERVED_SUBJECT_PREFIX: &str = "tag:theligi:subject/";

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
    /// Returns an error when a required fact field is empty, when
    /// `subject`/`predicate`/`object` exceed [`MAX_FACT_LENGTHS`] bytes, or
    /// when the subject verbatim-uses [`RESERVED_SUBJECT_PREFIX`] (the RDF
    /// projection envelope would silently re-decode it on a later read).
    pub fn validate(&self) -> Result<()> {
        if self.subject.trim().is_empty()
            || self.predicate.trim().is_empty()
            || self.object.trim().is_empty()
        {
            return Err(KnowledgeError::InvalidFact(
                "subject, predicate, and object are required".to_string(),
            ));
        }
        if self.subject.len() > MAX_FACT_LENGTHS
            || self.predicate.len() > MAX_FACT_LENGTHS
            || self.object.len() > MAX_FACT_LENGTHS
        {
            return Err(KnowledgeError::InvalidFact(format!(
                "subject, predicate, and object must each be at most {MAX_FACT_LENGTHS} bytes"
            )));
        }
        if self.subject.starts_with(RESERVED_SUBJECT_PREFIX) {
            return Err(KnowledgeError::InvalidFact(format!(
                "subject starts with the reserved projection prefix \
                 {RESERVED_SUBJECT_PREFIX}; free-form subjects are re-rooted \
                 under it automatically and verbatim use would silently \
                 mutate on a later decode"
            )));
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

pub mod campaign;
pub mod helixdb_backend;
pub mod oxigraph_backend;
pub mod oxigraph_real;
pub mod projection;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn fact_with(subject: String, predicate: String, object: String) -> ProjectedFact {
        ProjectedFact {
            id: Uuid::nil(),
            subject,
            predicate,
            object,
            metadata: ProjectionMetadata {
                version: "test-version".to_string(),
                source: "validate-test".to_string(),
                content_hash: "test-content-hash".to_string(),
                projected_at_ms: 0,
            },
        }
    }

    #[test]
    fn fact_lengths_are_capped_per_field() {
        let at_cap = fact_with(
            "s".repeat(MAX_FACT_LENGTHS),
            "p".repeat(MAX_FACT_LENGTHS),
            "o".repeat(MAX_FACT_LENGTHS),
        );
        assert!(
            matches!(at_cap.validate(), Ok(())),
            "a field exactly at the cap is valid"
        );

        let over_subject = fact_with(
            "s".repeat(MAX_FACT_LENGTHS + 1),
            "p".to_string(),
            "o".to_string(),
        );
        assert!(matches!(
            over_subject.validate(),
            Err(KnowledgeError::InvalidFact(_))
        ));

        let over_predicate = fact_with(
            "s".to_string(),
            "p".repeat(MAX_FACT_LENGTHS + 1),
            "o".to_string(),
        );
        assert!(matches!(
            over_predicate.validate(),
            Err(KnowledgeError::InvalidFact(_))
        ));

        let over_object = fact_with(
            "s".to_string(),
            "p".to_string(),
            "o".repeat(MAX_FACT_LENGTHS + 1),
        );
        assert!(matches!(
            over_object.validate(),
            Err(KnowledgeError::InvalidFact(_))
        ));
    }

    #[test]
    fn verbatim_envelope_subjects_are_rejected_not_silently_mutated() {
        let reserved = fact_with(
            format!("{RESERVED_SUBJECT_PREFIX}verbatim"),
            "p".to_string(),
            "o".to_string(),
        );
        assert!(matches!(
            reserved.validate(),
            Err(KnowledgeError::InvalidFact(message))
                if message.contains(RESERVED_SUBJECT_PREFIX)
        ));
    }

    #[test]
    fn empty_fields_still_fail_validation() {
        for mut blank in [
            fact_with(String::new(), "p".into(), "o".into()),
            fact_with("s".into(), String::new(), "o".into()),
            fact_with("s".into(), "p".into(), String::new()),
        ] {
            blank.metadata = ProjectionMetadata {
                version: String::new(),
                source: String::new(),
                content_hash: String::new(),
                projected_at_ms: 0,
            };
            assert!(matches!(
                blank.validate(),
                Err(KnowledgeError::InvalidFact(_))
            ));
        }
    }
}
