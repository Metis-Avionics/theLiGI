//! # theligi-validation
//!
//! Series invariants: every `ContentSeries` must contain exactly 6 posts,
//! share a common topic/thesis, maintain causal consistency between
//! claims, and have verifiable lineage for each artifact.

#![deny(warnings)]
#![warn(clippy::pedantic)]
#![warn(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::missing_errors_doc
)]

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type NodeId = Uuid;
pub type SeriesId = Uuid;

/// Result of validating a single `ContentSeries`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationResult {
    pub series_id: SeriesId,
    pub passed: bool,
    pub violations: Vec<Violation>,
}

impl ValidationResult {
    #[must_use]
    pub fn ok(series_id: SeriesId) -> Self {
        Self {
            series_id,
            passed: true,
            violations: Vec::new(),
        }
    }

    #[must_use]
    pub fn failed(series_id: SeriesId, violations: Vec<Violation>) -> Self {
        Self {
            series_id,
            passed: false,
            violations,
        }
    }
}

/// A single invariant violation detected during validation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Violation {
    pub rule: ViolationRule,
    pub message: String,
    pub severity: Severity,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ViolationRule {
    PostCount,
    SharedTopic,
    SharedThesis,
    CausalConsistency,
    Lineage,
    Evidence,
    ArtifactMetadata,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

/// Aggregate validation report over a collection of series.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ValidationReport {
    pub total_series: usize,
    pub passed: usize,
    pub failed: usize,
    pub results: Vec<ValidationResult>,
    pub all_violations: Vec<Violation>,
}

/// Errors produced during validation.
#[derive(Debug, thiserror::Error)]
pub enum ValidationError {
    #[error("series not found: {0}")]
    SeriesNotFound(SeriesId),

    #[error("invariant violation: {0}")]
    Invariant(String),
}

pub type ValidationResultType<T> = std::result::Result<T, ValidationError>;

/// Trait for validating `ContentSeries` invariants.
#[async_trait::async_trait]
pub trait SeriesValidator: Send + Sync {
    async fn validate_series(&self, series_id: SeriesId) -> ValidationResultType<ValidationResult>;

    async fn validate_batch(
        &self,
        series_ids: &[SeriesId],
    ) -> ValidationResultType<ValidationReport>;

    async fn validate_post_count(
        &self,
        series_id: SeriesId,
        expected: usize,
    ) -> ValidationResultType<bool>;

    async fn validate_shared_topic(&self, series_id: SeriesId) -> ValidationResultType<bool>;

    async fn validate_shared_thesis(&self, series_id: SeriesId) -> ValidationResultType<bool>;

    async fn validate_causal_consistency(&self, series_id: SeriesId) -> ValidationResultType<bool>;

    async fn validate_lineage(&self, series_id: SeriesId) -> ValidationResultType<bool>;

    async fn validate_state_machine(
        &self,
        series_id: SeriesId,
        state_machine: &theligi_content::SeriesStateMachine,
    ) -> ValidationResultType<bool>;

    async fn validate_causal_dag(&self, series_id: SeriesId) -> ValidationResultType<bool>;

    async fn validate_topic_stream_append_only(
        &self,
        series_id: SeriesId,
        contract: &theligi_content::TopicStreamContract,
    ) -> ValidationResultType<bool>;
}

pub mod report;
pub mod rules;

/// Validate a materialized series before it can enter the publishing state.
///
/// A series identifier alone is intentionally insufficient: returning success
/// without the graph would make the invariant checker a silent bypass.
#[must_use]
pub fn validate_materialized_series(
    series: &theligi_content::ContentSeries,
    artifacts: &[theligi_content::ContentArtifact],
    claims: &[theligi_content::Claim],
    evidence: &[theligi_content::Evidence],
) -> ValidationResult {
    let mut violations = Vec::new();
    let post_count = series.post_ids.len();
    if post_count != 6
        || series
            .post_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != 6
    {
        violations.push(Violation {
            rule: ViolationRule::PostCount,
            message: format!("series must contain exactly 6 unique posts; found {post_count}"),
            severity: Severity::Error,
        });
    }
    if series.topic_ids.is_empty() {
        violations.push(Violation {
            rule: ViolationRule::SharedTopic,
            message: "series has no locked topic".to_string(),
            severity: Severity::Error,
        });
    }
    if series.thesis.trim().is_empty() {
        violations.push(Violation {
            rule: ViolationRule::SharedThesis,
            message: "series thesis is empty".to_string(),
            severity: Severity::Error,
        });
    }

    let artifact_ids: std::collections::HashSet<_> =
        artifacts.iter().map(|artifact| artifact.id).collect();
    let sequences: std::collections::HashSet<_> =
        artifacts.iter().map(|artifact| artifact.sequence).collect();
    if artifacts.len() != 6
        || series.post_ids.iter().any(|id| !artifact_ids.contains(id))
        || artifacts
            .iter()
            .any(|artifact| artifact.series_id != series.id)
        || sequences != (0..6).collect::<std::collections::HashSet<_>>()
    {
        violations.push(Violation {
            rule: ViolationRule::CausalConsistency,
            message: "materialized posts must belong to the series and have sequences 0..5"
                .to_string(),
            severity: Severity::Error,
        });
    }

    let claim_ids: std::collections::HashSet<_> = claims.iter().map(|claim| claim.id).collect();
    if claims
        .iter()
        .any(|claim| !artifact_ids.contains(&claim.artifact_id))
        || evidence.iter().any(|item| {
            !claim_ids.contains(&item.claim_id)
                || item.excerpt.trim().is_empty()
                || item.source_url.is_none()
        })
        || evidence.is_empty()
    {
        violations.push(Violation {
            rule: ViolationRule::Evidence,
            message: "every evidence item needs a claim, source URL, and excerpt".to_string(),
            severity: Severity::Error,
        });
    }

    if artifacts.iter().any(|artifact| {
        !artifact.properties.contains_key("schema_version")
            || !artifact.properties.contains_key("content_hash")
            || !artifact.properties.contains_key("lineage")
    }) {
        violations.push(Violation {
            rule: ViolationRule::ArtifactMetadata,
            message: "every artifact needs schema_version, content_hash, and lineage".to_string(),
            severity: Severity::Error,
        });
    }

    if violations.is_empty() {
        ValidationResult::ok(series.id)
    } else {
        ValidationResult::failed(series.id, violations)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn violation_rule_display() {
        assert_eq!(format!("{:?}", ViolationRule::PostCount), "PostCount");
        assert_eq!(format!("{:?}", ViolationRule::SharedTopic), "SharedTopic");
    }

    #[test]
    fn severity_ordering() {
        assert!(Severity::Warning > Severity::Error);
        assert!(Severity::Info > Severity::Warning);
        assert!(Severity::Info > Severity::Error);
    }

    #[test]
    fn validation_result_failed() {
        let result = ValidationResult::failed(
            Uuid::new_v4(),
            vec![Violation {
                rule: ViolationRule::PostCount,
                message: "expected 6".into(),
                severity: Severity::Error,
            }],
        );
        assert!(!result.passed);
        assert_eq!(result.violations.len(), 1);
    }

    #[test]
    fn materialized_series_rejects_missing_evidence_and_metadata() {
        let series = theligi_content::ContentSeries::new("Test", "Thesis");
        let result = validate_materialized_series(&series, &[], &[], &[]);
        assert!(!result.passed);
        assert!(
            result
                .violations
                .iter()
                .any(|violation| violation.rule == ViolationRule::Evidence)
        );
    }
}
