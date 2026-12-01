//! Closed-loop compliance policy controls for AI, security, and privacy.
//!
//! This module maps operational gates to the named frameworks. It does not
//! claim legal certification; applicability and legal interpretation remain
//! subject to qualified counsel and an organization-specific assessment.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use thiserror::Error;
use uuid::Uuid;

/// Covered control families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Framework {
    EuAiAct,
    NistAiRmf,
    Iso42001,
    Iso27001,
    Nist80053,
    RegionalRegister,
    Gdpr,
    ProductDesign,
}

/// Jurisdiction-specific applicability entries for EMEA and North America.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RegionalRegulation {
    EuAiAct,
    Gdpr,
    UkGdprAndDataProtectionAct,
    SwissFadp,
    UsFederalAndStatePrivacy,
    UsFtcAct,
    UsSectoralAiAndPrivacy,
    CcpaCpra,
    CanadaPipeda,
    QuebecLaw25,
    MexicoLfpdppp,
}

/// Deployment region relevant to applicability review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Jurisdiction {
    Eea,
    UnitedStates,
    Canada,
    Mexico,
    MultiRegion,
}

/// AI risk category used to select mandatory controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AiRiskClass {
    Prohibited,
    High,
    Limited,
    Minimal,
    Undetermined,
}

/// Input context for a compliance decision.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceContext {
    pub decision_id: Uuid,
    pub jurisdiction: Jurisdiction,
    pub risk_class: AiRiskClass,
    pub processes_personal_data: bool,
    pub affects_natural_persons: bool,
    pub model_version: String,
    pub purpose: String,
    pub applicable_regulations: Vec<RegionalRegulation>,
}

/// Evidence attached to a control evaluation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlEvidence {
    pub framework: Framework,
    pub control_id: String,
    pub evidence_hash: String,
    pub source: String,
    pub collected_at_ms: i64,
}

/// Closed-loop outcome fed to remediation and telemetry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceFeedback {
    pub decision_id: Uuid,
    pub control_id: String,
    pub violation: String,
    pub remediation: String,
}

/// Policy outcome. `Deny` is the only result that can block execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ComplianceDecision {
    Allow,
    Deny,
    NeedsReview,
}

/// Full compliance decision and its evidence trail.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceReport {
    pub decision_id: Uuid,
    pub decision: ComplianceDecision,
    pub frameworks: Vec<Framework>,
    pub missing_controls: Vec<String>,
    pub feedback: Vec<ComplianceFeedback>,
}

/// Fail-closed policy engine for the closed-loop AI system.
#[derive(Debug, Default)]
pub struct CompliancePolicyEngine;

impl CompliancePolicyEngine {
    /// Evaluate all mandatory controls for a request.
    pub fn evaluate(
        &self,
        context: &ComplianceContext,
        evidence: &[ControlEvidence],
    ) -> Result<ComplianceReport, ComplianceError> {
        if context.model_version.trim().is_empty() || context.purpose.trim().is_empty() {
            return Err(ComplianceError::MissingDecisionContext);
        }
        if context.risk_class == AiRiskClass::Prohibited {
            return Ok(self.denied(context, vec!["eu_ai_act.prohibited_practice".to_string()]));
        }

        let frameworks = [
            Framework::EuAiAct,
            Framework::NistAiRmf,
            Framework::Iso42001,
            Framework::Iso27001,
        ];
        let mut required = vec![
            (Framework::NistAiRmf, "nist.govern"),
            (Framework::NistAiRmf, "nist.map"),
            (Framework::NistAiRmf, "nist.measure"),
            (Framework::NistAiRmf, "nist.manage"),
            (Framework::Iso42001, "iso42001.aims_policy"),
            (Framework::Iso42001, "iso42001.lifecycle_risk"),
            (Framework::Iso27001, "iso27001.isms_risk_treatment"),
            (Framework::Iso27001, "iso27001.access_control"),
            (
                Framework::Iso27001,
                "iso27001.confidentiality_integrity_availability",
            ),
            (
                Framework::Nist80053,
                "nist80053.control_selection_and_tailoring",
            ),
            (Framework::Nist80053, "nist80053.ac.access_control"),
            (
                Framework::Nist80053,
                "nist80053.au.audit_and_accountability",
            ),
            (
                Framework::Nist80053,
                "nist80053.ia.identification_and_authentication",
            ),
            (Framework::Nist80053, "nist80053.ra.risk_assessment"),
            (
                Framework::Nist80053,
                "nist80053.sc.system_communications_protection",
            ),
            (
                Framework::Nist80053,
                "nist80053.si.system_and_information_integrity",
            ),
            (Framework::EuAiAct, "eu_ai_act.risk_management"),
            (Framework::EuAiAct, "eu_ai_act.logging_traceability"),
            (Framework::EuAiAct, "eu_ai_act.transparency"),
        ];

        if matches!(
            context.risk_class,
            AiRiskClass::High | AiRiskClass::Undetermined
        ) {
            required.extend([
                (Framework::EuAiAct, "eu_ai_act.human_oversight"),
                (Framework::EuAiAct, "eu_ai_act.data_governance"),
                (Framework::EuAiAct, "eu_ai_act.technical_documentation"),
                (
                    Framework::EuAiAct,
                    "eu_ai_act.accuracy_robustness_cybersecurity",
                ),
            ]);
        }
        if context.processes_personal_data {
            required.extend([
                (Framework::Nist80053, "nist80053.pt.privacy"),
                (Framework::Gdpr, "gdpr.lawful_basis"),
                (Framework::Gdpr, "gdpr.purpose_limitation_data_minimisation"),
                (Framework::Gdpr, "gdpr.retention_and_erasure"),
                (Framework::Gdpr, "gdpr.data_subject_rights"),
                (Framework::Gdpr, "gdpr.security_of_processing"),
                (Framework::Gdpr, "gdpr.dpia_and_breach_response"),
            ]);
        }
        if context.affects_natural_persons
            || matches!(
                context.risk_class,
                AiRiskClass::High | AiRiskClass::Undetermined
            )
        {
            required.extend([
                (Framework::Nist80053, "nist80053.ir.incident_response"),
                (
                    Framework::Nist80053,
                    "nist80053.cm.configuration_management",
                ),
                (
                    Framework::Nist80053,
                    "nist80053.sa.system_and_services_acquisition",
                ),
            ]);
        }
        required.push((Framework::Iso27001, "scope.legal_applicability_review"));
        required.extend([
            (Framework::ProductDesign, "ux.hicks_law"),
            (Framework::ProductDesign, "ux.fitts_law"),
            (Framework::ProductDesign, "ux.jakobs_law"),
            (Framework::ProductDesign, "ux.law_of_proximity"),
            (Framework::ProductDesign, "ux.millers_law"),
            (Framework::ProductDesign, "ux.doherty_threshold"),
            (Framework::ProductDesign, "ux.von_restorff_effect"),
            (Framework::ProductDesign, "ux.minimize_target_distance"),
            (Framework::ProductDesign, "ux.serial_position_effect"),
            (Framework::ProductDesign, "ux.peak_end_rule"),
            (Framework::ProductDesign, "ux.zeigarnik_effect"),
            (Framework::ProductDesign, "ux.law_of_pragnanz"),
            (Framework::ProductDesign, "ux.law_of_similarity"),
            (Framework::ProductDesign, "ux.uniform_connectedness"),
            (Framework::ProductDesign, "ux.teslers_law"),
            (Framework::ProductDesign, "ux.postels_law"),
            (Framework::ProductDesign, "ux.parkinsons_law"),
            (Framework::ProductDesign, "ux.occams_razor"),
            (Framework::ProductDesign, "ux.pareto_principle"),
        ]);
        if matches!(
            context.jurisdiction,
            Jurisdiction::UnitedStates
                | Jurisdiction::Canada
                | Jurisdiction::Mexico
                | Jurisdiction::MultiRegion
        ) {
            required.push((
                Framework::Iso27001,
                "scope.north_america_jurisdiction_review",
            ));
        }

        for regulation in &context.applicable_regulations {
            let control = match regulation {
                RegionalRegulation::EuAiAct => "regional.eu_ai_act_applicability",
                RegionalRegulation::Gdpr => "regional.gdpr_applicability",
                RegionalRegulation::UkGdprAndDataProtectionAct => {
                    "regional.uk_gdpr_and_dpa_applicability"
                }
                RegionalRegulation::SwissFadp => "regional.swiss_fadp_applicability",
                RegionalRegulation::UsFederalAndStatePrivacy => {
                    "regional.us_federal_and_state_privacy_applicability"
                }
                RegionalRegulation::UsFtcAct => "regional.us_ftc_act_applicability",
                RegionalRegulation::UsSectoralAiAndPrivacy => {
                    "regional.us_sectoral_ai_privacy_applicability"
                }
                RegionalRegulation::CcpaCpra => "regional.ccpa_cpra_applicability",
                RegionalRegulation::CanadaPipeda => "regional.canada_pipeda_applicability",
                RegionalRegulation::QuebecLaw25 => "regional.quebec_law_25_applicability",
                RegionalRegulation::MexicoLfpdppp => "regional.mexico_lfpdppp_applicability",
            };
            required.push((Framework::RegionalRegister, control));
        }

        let present: HashSet<(&Framework, &str)> = evidence
            .iter()
            .map(|item| (&item.framework, item.control_id.as_str()))
            .collect();
        let missing: Vec<String> = required
            .iter()
            .filter(|(framework, control)| !present.contains(&(framework, *control)))
            .map(|(_, control)| (*control).to_string())
            .collect();
        if missing.is_empty() {
            Ok(ComplianceReport {
                decision_id: context.decision_id,
                decision: ComplianceDecision::Allow,
                frameworks: frameworks
                    .iter()
                    .copied()
                    .chain([
                        Framework::Nist80053,
                        Framework::RegionalRegister,
                        Framework::ProductDesign,
                    ])
                    .collect(),
                missing_controls: Vec::new(),
                feedback: Vec::new(),
            })
        } else {
            Ok(self.denied(context, missing))
        }
    }

    fn denied(&self, context: &ComplianceContext, missing: Vec<String>) -> ComplianceReport {
        let feedback = missing
            .iter()
            .map(|control_id| ComplianceFeedback {
                decision_id: context.decision_id,
                control_id: control_id.clone(),
                violation: "required compliance evidence is missing".to_string(),
                remediation: "collect verified evidence or keep the action blocked".to_string(),
            })
            .collect();
        ComplianceReport {
            decision_id: context.decision_id,
            decision: ComplianceDecision::Deny,
            frameworks: vec![
                Framework::EuAiAct,
                Framework::NistAiRmf,
                Framework::Iso42001,
                Framework::Iso27001,
                Framework::Nist80053,
                Framework::RegionalRegister,
                Framework::Gdpr,
                Framework::ProductDesign,
            ],
            missing_controls: missing,
            feedback,
        }
    }
}

#[derive(Debug, Error)]
pub enum ComplianceError {
    #[error("decision context requires model version and purpose")]
    MissingDecisionContext,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> ComplianceContext {
        ComplianceContext {
            decision_id: Uuid::new_v4(),
            jurisdiction: Jurisdiction::MultiRegion,
            risk_class: AiRiskClass::High,
            processes_personal_data: true,
            affects_natural_persons: true,
            model_version: "model-1".to_string(),
            purpose: "topic recommendation".to_string(),
            applicable_regulations: vec![
                RegionalRegulation::Gdpr,
                RegionalRegulation::UsFederalAndStatePrivacy,
            ],
        }
    }

    #[test]
    fn missing_controls_deny_and_emit_feedback() {
        let engine = CompliancePolicyEngine;
        let report = engine.evaluate(&context(), &[]);
        assert!(report.is_ok());
        let report = report.expect("report");
        assert_eq!(report.decision, ComplianceDecision::Deny);
        assert!(!report.feedback.is_empty());
    }

    #[test]
    fn prohibited_risk_is_denied_without_fallback() {
        let engine = CompliancePolicyEngine;
        let mut request = context();
        request.risk_class = AiRiskClass::Prohibited;
        let report = engine.evaluate(&request, &[]).expect("report");
        assert_eq!(report.decision, ComplianceDecision::Deny);
        assert!(
            report
                .missing_controls
                .iter()
                .any(|control| control.contains("prohibited"))
        );
    }

    #[test]
    fn missing_model_context_is_an_error() {
        let engine = CompliancePolicyEngine;
        let mut request = context();
        request.model_version.clear();
        assert!(matches!(
            engine.evaluate(&request, &[]),
            Err(ComplianceError::MissingDecisionContext)
        ));
    }
}
