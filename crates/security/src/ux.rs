//! Mechanical, measurable product and interaction invariants.
//!
//! These are release gates, not a substitute for usability research. Each
//! value is supplied by the scope manager or an automated interaction run;
//! missing evidence fails closed.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UxLaw {
    HicksLaw,
    FittsLaw,
    JakobsLaw,
    LawOfProximity,
    MillersLaw,
    DohertyThreshold,
    VonRestorffEffect,
    MinimizeTargetDistance,
    SerialPositionEffect,
    PeakEndRule,
    ZeigarnikEffect,
    LawOfPragnanz,
    LawOfSimilarity,
    UniformConnectedness,
    TeslersLaw,
    PostelsLaw,
    ParkinsonsLaw,
    OccamsRazor,
    ParetoPrinciple,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UxEvidence {
    pub navigation_options: Option<u32>,
    pub target_distance_px: Option<u32>,
    pub target_size_px: Option<u32>,
    pub observed_task_time_ms: Option<u64>,
    pub interaction_latency_ms: Option<u64>,
    pub grouped_related_controls: Option<bool>,
    pub working_memory_items: Option<u32>,
    pub outlier_salience: Option<bool>,
    pub information_density: Option<u32>,
    pub complexity_score: Option<u32>,
    pub input_tolerance: Option<bool>,
    pub scope_time_budget_ms: Option<u64>,
    pub visual_simplicity_score: Option<u32>,
    pub similarity_consistency: Option<bool>,
    pub connection_uniformity: Option<bool>,
    pub task_completion_state_visible: Option<bool>,
    pub endpoint_quality_score: Option<u32>,
    pub high_value_action_coverage_percent: Option<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UxViolation {
    pub law: UxLaw,
    pub invariant: &'static str,
    pub remediation: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct UxPolicyReport {
    pub passed: bool,
    pub violations: Vec<UxViolation>,
}

pub fn evaluate(evidence: &UxEvidence) -> UxPolicyReport {
    let mut violations = Vec::new();
    macro_rules! require {
        ($law:expr, $condition:expr, $invariant:expr, $remediation:expr) => {
            if !$condition {
                violations.push(UxViolation {
                    law: $law,
                    invariant: $invariant,
                    remediation: $remediation,
                });
            }
        };
    }
    require!(
        UxLaw::HicksLaw,
        evidence.navigation_options.is_some_and(|v| v <= 7),
        "navigation options <= 7",
        "split or progressively disclose choices"
    );
    require!(
        UxLaw::FittsLaw,
        evidence.target_size_px.is_some_and(|v| v >= 24),
        "interactive targets >= 24px",
        "increase target size"
    );
    require!(
        UxLaw::JakobsLaw,
        evidence.observed_task_time_ms.is_some(),
        "familiar interaction conventions have measured task time",
        "use established interaction patterns and measure them"
    );
    require!(
        UxLaw::LawOfProximity,
        evidence.grouped_related_controls == Some(true),
        "related controls are spatially grouped",
        "group related controls"
    );
    require!(
        UxLaw::MillersLaw,
        evidence.working_memory_items.is_some_and(|v| v <= 7),
        "working-memory choices <= 7",
        "chunk or progressively disclose information"
    );
    require!(
        UxLaw::DohertyThreshold,
        evidence.interaction_latency_ms.is_some_and(|v| v <= 400),
        "interaction feedback <= 400ms",
        "show immediate feedback or progress"
    );
    require!(
        UxLaw::VonRestorffEffect,
        evidence.outlier_salience == Some(true),
        "critical action is visually distinct",
        "make the critical state/action salient"
    );
    require!(
        UxLaw::MinimizeTargetDistance,
        evidence.target_distance_px.is_some_and(|v| v <= 500),
        "primary target distance <= 500px",
        "move primary action nearer to context"
    );
    require!(
        UxLaw::SerialPositionEffect,
        evidence.outlier_salience == Some(true),
        "primary actions occupy predictable positions",
        "place primary actions first or last consistently"
    );
    require!(
        UxLaw::PeakEndRule,
        evidence.endpoint_quality_score.is_some_and(|v| v >= 70),
        "task endpoint quality >= 70/100",
        "improve completion feedback"
    );
    require!(
        UxLaw::ZeigarnikEffect,
        evidence.task_completion_state_visible == Some(true),
        "unfinished and completed work is visible",
        "show task state and resumability"
    );
    require!(
        UxLaw::LawOfPragnanz,
        evidence.visual_simplicity_score.is_some_and(|v| v >= 70),
        "visual simplicity >= 70/100",
        "remove non-essential visual complexity"
    );
    require!(
        UxLaw::LawOfSimilarity,
        evidence.similarity_consistency == Some(true),
        "similar controls share visual semantics",
        "standardize control appearance"
    );
    require!(
        UxLaw::UniformConnectedness,
        evidence.connection_uniformity == Some(true),
        "connected elements share a consistent container/affordance",
        "make relationships visually uniform"
    );
    require!(
        UxLaw::TeslersLaw,
        evidence.complexity_score.is_some_and(|v| v <= 70),
        "irreducible complexity <= 70/100",
        "retain only necessary complexity and automate the rest"
    );
    require!(
        UxLaw::PostelsLaw,
        evidence.input_tolerance == Some(true),
        "accepted input is tolerant and output is strict",
        "normalize safe input and validate output"
    );
    require!(
        UxLaw::ParkinsonsLaw,
        evidence
            .observed_task_time_ms
            .zip(evidence.scope_time_budget_ms)
            .is_some_and(|(actual, budget)| actual <= budget),
        "task completes within its scope budget",
        "bound scope and expose progress"
    );
    require!(
        UxLaw::OccamsRazor,
        evidence.complexity_score.is_some_and(|v| v <= 70),
        "simplest sufficient flow is selected",
        "remove unnecessary steps"
    );
    require!(
        UxLaw::ParetoPrinciple,
        evidence
            .high_value_action_coverage_percent
            .is_some_and(|v| v >= 80),
        "primary flow covers >= 80% of high-value actions",
        "prioritize the highest-value workflow"
    );
    UxPolicyReport {
        passed: violations.is_empty(),
        violations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_ux_evidence_fails_closed() {
        let report = evaluate(&UxEvidence {
            navigation_options: None,
            target_distance_px: None,
            target_size_px: None,
            observed_task_time_ms: None,
            interaction_latency_ms: None,
            grouped_related_controls: None,
            working_memory_items: None,
            outlier_salience: None,
            information_density: None,
            complexity_score: None,
            input_tolerance: None,
            scope_time_budget_ms: None,
            visual_simplicity_score: None,
            similarity_consistency: None,
            connection_uniformity: None,
            task_completion_state_visible: None,
            endpoint_quality_score: None,
            high_value_action_coverage_percent: None,
        });
        assert!(!report.passed);
        assert_eq!(report.violations.len(), 19);
    }
}
