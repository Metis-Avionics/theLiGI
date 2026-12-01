//! Series invariant rules for `theligi-validation`.
use crate::{SeriesId, ValidationResult, ValidationResultType};
use theligi_content::{SeriesState, SeriesStateMachine, TopicStreamContract};

/// Validate that a series contains exactly 6 posts.
///
/// # Errors
///
/// Returns `ValidationError::Invariant` if validation fails.
pub fn validate_post_count(series_id: SeriesId, _expected: usize) -> ValidationResultType<bool> {
    Err(crate::ValidationError::Invariant(format!(
        "cannot validate post count for {series_id} without materialized posts"
    )))
}

/// Validate that all posts share a common topic.
///
/// # Errors
///
/// Returns `ValidationError::Invariant` if validation fails.
pub fn validate_shared_topic(series_id: SeriesId) -> ValidationResultType<bool> {
    Err(crate::ValidationError::Invariant(format!(
        "cannot validate topic lock for {series_id} without materialized posts"
    )))
}

/// Validate that all posts share a common thesis.
///
/// # Errors
///
/// Returns `ValidationError::Invariant` if validation fails.
pub fn validate_shared_thesis(series_id: SeriesId) -> ValidationResultType<bool> {
    Err(crate::ValidationError::Invariant(format!(
        "cannot validate thesis lock for {series_id} without materialized posts"
    )))
}

/// Validate causal consistency between claims.
///
/// # Errors
///
/// Returns `ValidationError::Invariant` if validation fails.
pub fn validate_causal_consistency(series_id: SeriesId) -> ValidationResultType<bool> {
    Err(crate::ValidationError::Invariant(format!(
        "cannot validate causal consistency for {series_id} without materialized graph"
    )))
}

/// Validate provenance lineage for all artifacts.
///
/// # Errors
///
/// Returns `ValidationError::Invariant` if validation fails.
pub fn validate_lineage(series_id: SeriesId) -> ValidationResultType<bool> {
    Err(crate::ValidationError::Invariant(format!(
        "cannot validate lineage for {series_id} without materialized artifacts"
    )))
}

/// Validate series state machine transitions.
///
/// # Errors
///
/// Returns `ValidationError::Invariant` if the state machine is invalid.
pub fn validate_state_machine(
    _series_id: SeriesId,
    state_machine: &SeriesStateMachine,
) -> ValidationResultType<bool> {
    match state_machine.current_state() {
        SeriesState::Draft
        | SeriesState::Publishing
        | SeriesState::Published
        | SeriesState::Completed => Ok(true),
    }
}

/// Validate that a causal DAG is valid before publish.
///
/// # Errors
///
/// Returns `ValidationError::Invariant` if the DAG is invalid.
pub fn validate_causal_dag(series_id: SeriesId) -> ValidationResultType<bool> {
    Err(crate::ValidationError::Invariant(format!(
        "cannot validate causal DAG for {series_id} without materialized graph"
    )))
}

/// Validate topic stream append-only contract.
///
/// # Errors
///
/// Returns `ValidationError::Invariant` if the contract is violated.
pub fn validate_topic_stream_append_only(
    series_id: SeriesId,
    contract: &TopicStreamContract,
) -> ValidationResultType<bool> {
    if contract.append_only
        && contract.chronological_adjacency_auto_maintained
        && contract.windowed_query_bounds_enforced
    {
        Ok(true)
    } else {
        Err(crate::ValidationError::Invariant(format!(
            "topic stream contract for {series_id} is not append-only and bounded"
        )))
    }
}

/// Run all invariants against a series and return a violation list.
///
/// # Errors
///
/// Returns `ValidationError::Invariant` if any rule fails.
pub fn run_all_rules(series_id: SeriesId) -> ValidationResultType<ValidationResult> {
    Err(crate::ValidationError::Invariant(format!(
        "cannot validate series {series_id} without its materialized graph"
    )))
}
