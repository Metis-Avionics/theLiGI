//! theLiGI's policy-bounded RIG agentic overlay.
//!
//! RIG is optional at this boundary. Agent proposals remain typed,
//! recommendation-only, provenance-bearing, and subject to theLiGI policy
//! engine before any command can be executed.

#![deny(warnings)]
#![warn(clippy::pedantic)]

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

/// Agent capabilities are deliberately narrower than platform capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentCapability {
    Observe,
    Query,
    Recommend,
    Draft,
}

/// Evidence reference required for an agent proposal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceRef {
    pub id: Uuid,
    pub source: String,
    pub content_hash: String,
    pub retrieved_at_ms: i64,
}

/// A bounded request entering the agent overlay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRequest {
    pub id: Uuid,
    pub capability: AgentCapability,
    pub goal: String,
    pub schema_version: String,
    pub correlation_id: Uuid,
    pub evidence: Vec<EvidenceRef>,
}

/// An agent proposal. It is not an executable command.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentProposal {
    pub id: Uuid,
    pub request_id: Uuid,
    pub recommendation: String,
    pub confidence: f64,
    pub model_version: String,
    pub dataset_version: String,
    pub feature_schema_version: String,
    pub trace: Vec<String>,
}

impl AgentProposal {
    /// # Errors
    ///
    /// Returns an error when confidence or provenance is invalid.
    pub fn validate(&self) -> Result<(), AgenticError> {
        if !(0.0..=1.0).contains(&self.confidence) || !self.confidence.is_finite() {
            return Err(AgenticError::InvalidConfidence);
        }
        if self.model_version.trim().is_empty()
            || self.dataset_version.trim().is_empty()
            || self.feature_schema_version.trim().is_empty()
            || self.trace.is_empty()
        {
            return Err(AgenticError::MissingProvenance);
        }
        Ok(())
    }
}

/// Falsifiable hypothesis attached to a recommendation or analysis run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hypothesis {
    pub id: Uuid,
    pub statement: String,
    pub predictions: Vec<String>,
    pub falsifiers: Vec<String>,
    pub evidence_ids: Vec<Uuid>,
}

impl Hypothesis {
    /// # Errors
    ///
    /// Returns an error when the hypothesis is not falsifiable.
    pub fn validate(&self) -> Result<(), AgenticError> {
        if self.statement.trim().is_empty()
            || self.predictions.is_empty()
            || self.falsifiers.is_empty()
            || self.evidence_ids.is_empty()
        {
            return Err(AgenticError::UnfalsifiableHypothesis);
        }
        Ok(())
    }
}

/// Outcome fed back into the closed-loop policy and learning system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FalsificationOutcome {
    Supported,
    Refuted,
    Inconclusive,
}

/// Typed result for an evaluated hypothesis.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HypothesisResult {
    pub hypothesis_id: Uuid,
    pub outcome: FalsificationOutcome,
    pub observed_evidence_ids: Vec<Uuid>,
    pub decision_trace: Vec<String>,
}

/// Policy errors are fail-closed and must be surfaced to the caller.
#[derive(Debug, Error)]
pub enum AgenticError {
    #[error("invalid confidence; expected a finite value between 0 and 1")]
    InvalidConfidence,
    #[error("model, dataset, feature schema, and trace provenance are required")]
    MissingProvenance,
    #[error("hypothesis must include predictions, falsifiers, and evidence")]
    UnfalsifiableHypothesis,
    #[error("agent capability is not allowed to perform this action")]
    CapabilityDenied,
}

/// Provider-neutral agent port. The optional `rig-runtime` feature can be
/// used by an adapter crate without exposing provider details to the core.
#[async_trait::async_trait]
pub trait AgentPort: Send + Sync {
    async fn propose(&self, request: AgentRequest) -> Result<AgentProposal, AgenticError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn valid_proposal(confidence: f64) -> AgentProposal {
        AgentProposal {
            id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
            recommendation: "retain".to_string(),
            confidence,
            model_version: "model-1".to_string(),
            dataset_version: "dataset-1".to_string(),
            feature_schema_version: "features-1".to_string(),
            trace: vec!["input:evidence".to_string()],
        }
    }

    #[test]
    fn negative_case_rejects_missing_provenance() {
        let mut proposal = valid_proposal(0.5);
        proposal.model_version.clear();
        assert!(matches!(
            proposal.validate(),
            Err(AgenticError::MissingProvenance)
        ));
    }

    #[test]
    fn negative_case_rejects_unfalsifiable_hypothesis() {
        let hypothesis = Hypothesis {
            id: Uuid::new_v4(),
            statement: "claim".to_string(),
            predictions: Vec::new(),
            falsifiers: Vec::new(),
            evidence_ids: Vec::new(),
        };
        assert!(matches!(
            hypothesis.validate(),
            Err(AgenticError::UnfalsifiableHypothesis)
        ));
    }

    proptest! {
        #[test]
        fn property_confidence_validation_is_bounded(confidence in 0.0_f64..=1.0_f64) {
            prop_assert!(valid_proposal(confidence).validate().is_ok());
        }
    }

    #[test]
    fn stress_validates_many_proposals_without_stateful_side_effects() {
        for _ in 0..10_000 {
            assert!(valid_proposal(0.5).validate().is_ok());
        }
    }
}

#[cfg(all(test, feature = "loom-tests"))]
mod loom_tests {
    #[test]
    fn concurrent_evidence_counter_has_no_lost_updates() {
        loom::model(|| {
            use std::sync::Arc;
            let counter = Arc::new(loom::sync::atomic::AtomicUsize::new(0));
            let left = Arc::clone(&counter);
            let right = Arc::clone(&counter);
            let a = loom::thread::spawn(move || {
                left.fetch_add(1, loom::sync::atomic::Ordering::SeqCst);
            });
            let b = loom::thread::spawn(move || {
                right.fetch_add(1, loom::sync::atomic::Ordering::SeqCst);
            });
            a.join().expect("left thread");
            b.join().expect("right thread");
            assert_eq!(counter.load(loom::sync::atomic::Ordering::SeqCst), 2);
        });
    }
}
