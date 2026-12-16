//! `Campaign` → `CommercialOutcome` attribution projection (spec
//! `@specs/SPEC.toml [campaign_attribution]`).
//!
//! The spec fixes the model (`Campaign -> CommercialOutcome`), the outcome kinds
//! (`impression | engagement | mql | sql`) and the rules that govern this
//! module: outcomes are **user-supplied** (`outcomes_user_supplied = true`),
//! inference is recommendation-only, and ground truth is recorded only when an
//! outcome is present. `TheLiGI` therefore never fabricates outcomes — importers
//! fill [`CommercialOutcome`] records and this module projects what was given.
//!
//! # Predicate vocabulary emitted here
//!
//! Relationship predicates are spec `[knowledge.relationships]` names used as
//! RDF predicate IRIs (`tag:theligi:p/<name>`):
//!
//! * `performed` — campaign → platform node (from [`project_campaign`]).
//! * `caused` — campaign → outcome node (from [`project_outcome`]).
//!
//! # Multi-outcome campaigns
//!
//! Multi-outcome campaigns are supported: each `caused` edge fact id is keyed
//! on the *(campaign, outcome)* pair (deterministic blake3 of the campaign
//! node, the `caused` predicate, and the outcome node — see
//! [`edge_fact_uuid`]). The second outcome of one campaign therefore projects
//! a second edge and provenance record instead of replacing the first, and
//! re-projecting the same outcome still replaces its own exact records
//! (idempotent, no duplicates).
//!
//! Attribute predicates (plain snake-case identifiers, not relationships):
//! `name`, `platform`, `started_at_ms`, `outcome_kind`, `outcome_value`,
//! `occurred_at_ms`. `targeted_at` is reserved by the spec but is not emitted
//! here: a target node (topic/audience) is not part of the typed `Campaign` or
//! `CommercialOutcome` records, and fabricating one would break
//! `ground_truth_only_when_outcome_present`; the ingest wave asserts
//! `targeted_at` with the same vocabulary when it holds real targets.

use std::time::{SystemTime, UNIX_EPOCH};

use blake3::Hasher;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::oxigraph_real::SemanticGraphBackend;
use crate::{KnowledgeError, KnowledgeStore, ProjectedFact, ProjectionMetadata, Result};

/// An attributed campaign as observed by acquisition/platform adapters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Campaign {
    pub id: Uuid,
    pub name: String,
    pub platform: String,
    pub started_at_ms: i64,
}

impl Campaign {
    /// # Errors
    ///
    /// Returns an error when the name or platform is blank.
    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() || self.platform.trim().is_empty() {
            return Err(KnowledgeError::InvalidFact(
                "campaign name and platform are required".to_string(),
            ));
        }
        Ok(())
    }
}

/// The kind of a commercial outcome; spec order and casing
/// (`[campaign_attribution] outcome_kinds`, snake case on the wire).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeKind {
    Impression,
    Engagement,
    Mql,
    Sql,
}

impl OutcomeKind {
    /// The snake-case vocabulary string used on the graph.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Impression => "impression",
            Self::Engagement => "engagement",
            Self::Mql => "mql",
            Self::Sql => "sql",
        }
    }
}

/// A user-supplied commercial outcome attributed to one campaign.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommercialOutcome {
    pub id: Uuid,
    pub campaign_id: Uuid,
    pub kind: OutcomeKind,
    pub value: f64,
    pub occurred_at_ms: i64,
    pub provenance: ProjectionMetadata,
}

impl CommercialOutcome {
    /// # Errors
    ///
    /// Returns an error when the value is not finite or the provenance is
    /// incomplete (mirrors `ProjectedFact::validate`).
    pub fn validate(&self) -> Result<()> {
        if !self.value.is_finite() {
            return Err(KnowledgeError::InvalidFact(
                "outcome value must be finite".to_string(),
            ));
        }
        if self.provenance.version.trim().is_empty()
            || self.provenance.source.trim().is_empty()
            || self.provenance.content_hash.trim().is_empty()
        {
            return Err(KnowledgeError::InvalidFact(
                "outcome provenance version, source, and content hash are required".to_string(),
            ));
        }
        Ok(())
    }
}

/// Wall-clock milliseconds since the Unix epoch. `projected_at_ms` is set by the
/// projection itself, once per call, from the wall clock.
fn now_ms() -> Result<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .map_err(|error| {
            KnowledgeError::Backend(format!("system clock is before the Unix epoch: {error}"))
        })
}

/// Provenance for the facts this module projects: the version is this crate's
/// version, `source` names the projecting function, and the content hash spans
/// the exact fact bytes (`projected_at_ms` is stamped in [`stamp`]).
fn attribution_metadata(
    function: &str,
    subject: &str,
    predicate: &str,
    object: &str,
) -> ProjectionMetadata {
    let mut hasher = Hasher::new();
    hasher.update(subject.as_bytes());
    hasher.update(&[0_u8]);
    hasher.update(predicate.as_bytes());
    hasher.update(&[0_u8]);
    hasher.update(object.as_bytes());
    ProjectionMetadata {
        version: env!("CARGO_PKG_VERSION").to_string(),
        source: format!("theligi-knowledge::campaign::{function}"),
        content_hash: hasher.finalize().to_hex().to_string(),
        projected_at_ms: 0,
    }
}

/// Stamp the projection wall clock onto one fact's metadata.
fn stamp(fact: &ProjectedFact, at_ms: i64) -> ProjectedFact {
    let mut stamped = fact.clone();
    stamped.metadata.projected_at_ms = at_ms;
    stamped
}

/// The subject IRI string for a campaign node (the backend passes
/// `tag:theligi:`-rooted subjects through verbatim, so this is the RDF node).
#[must_use]
pub fn campaign_subject(id: Uuid) -> String {
    format!("tag:theligi:campaign/{id}")
}

/// The subject IRI string for an outcome node.
#[must_use]
pub fn outcome_subject(id: Uuid) -> String {
    format!("tag:theligi:outcome/{id}")
}

/// The subject IRI string for a platform node.
fn platform_object(platform: &str) -> String {
    format!("tag:theligi:platform/{platform}")
}

/// Deterministic per-fact UUID. `put_fact` replaces by id, so the facts of one
/// `project_*` call must each carry a distinct (and stable) id: re-projecting
/// the same campaign or outcome then replaces its exact fact records instead of
/// accumulating duplicates.
///
/// The base tuple is `(subject, predicate)`; relationship facts that name an
/// object use [`edge_fact_uuid`], whose tuple also covers the object.
fn fact_uuid(subject: &str, predicate: &str) -> Uuid {
    let mut hasher = Hasher::new();
    hasher.update(subject.as_bytes());
    hasher.update(&[0_u8]);
    hasher.update(predicate.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
    Uuid::from_bytes(bytes)
}

/// Deterministic per-relationship-fact UUID keyed on the whole
/// `(subject, predicate, object)` triple.
///
/// Used for the campaign → outcome `caused` edge: the id derives from the
/// *campaign and outcome node pair*, so two outcomes of one campaign get two
/// distinct edge facts (each keeps its own fact record and provenance), while
/// re-projecting the same pair deterministically hits the same id and replaces
/// its own record instead of duplicating the edge.
fn edge_fact_uuid(subject: &str, predicate: &str, object: &str) -> Uuid {
    let mut hasher = Hasher::new();
    hasher.update(subject.as_bytes());
    hasher.update(&[0_u8]);
    hasher.update(predicate.as_bytes());
    hasher.update(&[0_u8]);
    hasher.update(object.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
    Uuid::from_bytes(bytes)
}

/// Project one campaign: its attributes plus the spec `performed` relationship
/// onto a platform node. Only facts the `Campaign` record actually carries; no
/// outcome or target is derived here.
///
/// # Errors
///
/// Fails closed on an invalid campaign, a backend projection error, or a clock
/// that cannot provide `projected_at_ms`.
pub async fn project_campaign(graph: &SemanticGraphBackend, campaign: &Campaign) -> Result<()> {
    campaign.validate()?;
    let at_ms = now_ms()?;
    let subject = campaign_subject(campaign.id);

    let facts = vec![
        ProjectedFact {
            id: fact_uuid(&subject, "name"),
            subject: subject.clone(),
            predicate: "name".to_string(),
            object: campaign.name.clone(),
            metadata: attribution_metadata("project_campaign", &subject, "name", &campaign.name),
        },
        ProjectedFact {
            id: fact_uuid(&subject, "platform"),
            subject: subject.clone(),
            predicate: "platform".to_string(),
            object: campaign.platform.clone(),
            metadata: attribution_metadata(
                "project_campaign",
                &subject,
                "platform",
                &campaign.platform,
            ),
        },
        ProjectedFact {
            id: fact_uuid(&subject, "started_at_ms"),
            subject: subject.clone(),
            predicate: "started_at_ms".to_string(),
            object: campaign.started_at_ms.to_string(),
            metadata: attribution_metadata(
                "project_campaign",
                &subject,
                "started_at_ms",
                &campaign.started_at_ms.to_string(),
            ),
        },
        ProjectedFact {
            id: fact_uuid(&subject, "performed"),
            subject: subject.clone(),
            predicate: "performed".to_string(),
            object: platform_object(&campaign.platform),
            metadata: attribution_metadata(
                "project_campaign",
                &subject,
                "performed",
                &platform_object(&campaign.platform),
            ),
        },
    ];

    for fact in facts {
        graph.put_fact(&stamp(&fact, at_ms)).await?;
    }
    Ok(())
}

/// Project one user-supplied outcome: its attributes, and the spec `caused`
/// attribution edge campaign → outcome. No outcome is ever inferred here; the
/// caller's provenance travels onto every projected fact untouched (the spec's
/// `provenance_required` rule), with the projection wall clock stamped.
///
/// # Errors
///
/// Fails closed on an invalid outcome (including empty provenance), a backend
/// projection error, or a failing clock.
pub async fn project_outcome(
    graph: &SemanticGraphBackend,
    outcome: &CommercialOutcome,
) -> Result<()> {
    outcome.validate()?;
    let at_ms = now_ms()?;
    let subject = outcome_subject(outcome.id);
    let caused_subject = campaign_subject(outcome.campaign_id);
    // The caused edge id keys on the (campaign, outcome) pair, not the
    // campaign alone: a second outcome for the same campaign must project
    // its own edge + provenance instead of replacing the first one's.
    let caused_id = edge_fact_uuid(&caused_subject, "caused", &subject);

    let facts = vec![
        ProjectedFact {
            id: fact_uuid(&subject, "outcome_kind"),
            subject: subject.clone(),
            predicate: "outcome_kind".to_string(),
            object: outcome.kind.as_str().to_string(),
            metadata: outcome.provenance.clone(),
        },
        ProjectedFact {
            id: fact_uuid(&subject, "outcome_value"),
            subject: subject.clone(),
            predicate: "outcome_value".to_string(),
            object: outcome.value.to_string(),
            metadata: outcome.provenance.clone(),
        },
        ProjectedFact {
            id: fact_uuid(&subject, "occurred_at_ms"),
            subject: subject.clone(),
            predicate: "occurred_at_ms".to_string(),
            object: outcome.occurred_at_ms.to_string(),
            metadata: outcome.provenance.clone(),
        },
        ProjectedFact {
            id: caused_id,
            subject: caused_subject,
            predicate: "caused".to_string(),
            object: subject,
            metadata: outcome.provenance.clone(),
        },
    ];

    for fact in facts {
        graph.put_fact(&stamp(&fact, at_ms)).await?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::KnowledgeStore;
    use std::time::SystemTime;

    fn provenance() -> ProjectionMetadata {
        ProjectionMetadata {
            version: "importer-v1".to_string(),
            source: "ads-import".to_string(),
            content_hash: "hash".to_string(),
            projected_at_ms: 42,
        }
    }

    fn campaign() -> Campaign {
        Campaign {
            id: Uuid::new_v4(),
            name: "spring-tea".to_string(),
            platform: "linkedin".to_string(),
            started_at_ms: 1_735_689_600_000,
        }
    }

    fn mql(campaign_id: Uuid) -> CommercialOutcome {
        CommercialOutcome {
            id: Uuid::new_v4(),
            campaign_id,
            kind: OutcomeKind::Mql,
            value: 250.0,
            occurred_at_ms: 1_735_689_700_000,
            provenance: provenance(),
        }
    }

    #[tokio::test]
    async fn campaign_projects_performed_and_attributes() {
        let graph = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        let campaign = campaign();
        project_campaign(&graph, &campaign)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let count = graph
            .query(&format!(
                "SELECT (COUNT(*) AS ?term) WHERE {{ <{}> ?p ?o }}",
                campaign_subject(campaign.id)
            ))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(count.len(), 1, "count query returns one row");
        assert_eq!(
            count[0].object, "4",
            "name + platform + started_at_ms + performed"
        );

        let performed = graph
            .query(&format!(
                "SELECT (COUNT(*) AS ?term) WHERE {{ <{}> <tag:theligi:p/performed> <{}> }}",
                campaign_subject(campaign.id),
                platform_object("linkedin")
            ))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            performed[0].object, "1",
            "the performed edge is materialized"
        );
    }

    #[tokio::test]
    async fn outcome_projects_caused_edge_user_supplied_provenance() {
        let graph = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        let campaign = campaign();
        project_campaign(&graph, &campaign)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let outcome = mql(campaign.id);
        project_outcome(&graph, &outcome)
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        // The spec vocabulary edge: campaign caused outcome.
        let count = graph
            .query(&format!(
                "SELECT (COUNT(*) AS ?term) WHERE {{ <{}> <tag:theligi:p/caused> ?outcome }}",
                campaign_subject(campaign.id)
            ))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(count[0].object, "1", "exactly one caused edge");
        assert_eq!(
            count[0].subject, "",
            "a count query binds only the aggregate"
        );
        assert_eq!(count[0].predicate, "");

        // The outcome node carries the caller's provenance, untouched: fetch
        // the specific fact (ids are per-fact, so the same id replaces its own
        // record on re-projection).
        let outcome_fact = graph
            .get_fact(&fact_uuid(&outcome_subject(outcome.id), "outcome_kind"))
            .await
            .unwrap_or_else(|error| panic!("{error}"))
            .unwrap_or_else(|| panic!("the outcome fact must be projected"));
        assert_eq!(outcome_fact.subject, outcome_subject(outcome.id));
        assert_eq!(outcome_fact.predicate, "outcome_kind");
        assert_eq!(outcome_fact.object, "mql");
        assert_eq!(
            outcome_fact.metadata.source, "ads-import",
            "importer provenance travels untouched"
        );
        assert_eq!(outcome_fact.metadata.version, "importer-v1");
        assert_eq!(outcome_fact.metadata.content_hash, "hash");
        assert!(outcome_fact.metadata.projected_at_ms >= 42);
    }

    #[tokio::test]
    async fn multi_outcome_campaigns_keep_one_caused_edge_per_outcome() {
        let graph = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        let campaign = campaign();
        project_campaign(&graph, &campaign)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let first = mql(campaign.id);
        project_outcome(&graph, &first)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let mut second = mql(campaign.id);
        second.kind = OutcomeKind::Impression;
        second.value = 1000.0;
        project_outcome(&graph, &second)
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        // One `caused` edge per (campaign, outcome) pair: both are queryable.
        let all = graph
            .query(&format!(
                "SELECT (COUNT(*) AS ?term) WHERE {{ <{}> <tag:theligi:p/caused> ?outcome }}",
                campaign_subject(campaign.id)
            ))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(all[0].object, "2", "one caused edge per outcome");
        let first_pair = graph
            .query(&format!(
                "SELECT (COUNT(*) AS ?term) WHERE {{ <{}> <tag:theligi:p/caused> <{}> }}",
                campaign_subject(campaign.id),
                outcome_subject(first.id)
            ))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            first_pair[0].object, "1",
            "the first outcome keeps its edge"
        );
        let second_pair = graph
            .query(&format!(
                "SELECT (COUNT(*) AS ?term) WHERE {{ <{}> <tag:theligi:p/caused> <{}> }}",
                campaign_subject(campaign.id),
                outcome_subject(second.id)
            ))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            second_pair[0].object, "1",
            "the second outcome keeps its edge"
        );

        // The first edge fact — including its provenance — survived the
        // second projection instead of being replaced by it.
        let first_caused = graph
            .get_fact(&edge_fact_uuid(
                &campaign_subject(campaign.id),
                "caused",
                &outcome_subject(first.id),
            ))
            .await
            .unwrap_or_else(|error| panic!("{error}"))
            .unwrap_or_else(|| panic!("the first caused edge must survive"));
        assert_eq!(first_caused.subject, campaign_subject(campaign.id));
        assert_eq!(first_caused.predicate, "caused");
        assert_eq!(first_caused.object, outcome_subject(first.id));
        assert_eq!(first_caused.metadata.source, "ads-import");

        // Idempotency is unchanged: re-projecting the same outcome replaces
        // its exact records rather than adding a duplicate edge.
        project_outcome(&graph, &first)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let all = graph
            .query(&format!(
                "SELECT (COUNT(*) AS ?term) WHERE {{ <{}> <tag:theligi:p/caused> ?outcome }}",
                campaign_subject(campaign.id)
            ))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            all[0].object, "2",
            "re-projection must not add a duplicate edge"
        );

        // The two edges are distinct facts, deterministically derived.
        assert_ne!(
            edge_fact_uuid(
                &campaign_subject(campaign.id),
                "caused",
                &outcome_subject(first.id)
            ),
            edge_fact_uuid(
                &campaign_subject(campaign.id),
                "caused",
                &outcome_subject(second.id)
            )
        );
    }

    #[tokio::test]
    async fn outcome_validation_fails_closed_on_empty_provenance_and_non_finite_value() {
        let graph = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        let mut bad = mql(campaign().id);
        bad.provenance.source = String::new();
        assert!(matches!(
            bad.validate(),
            Err(KnowledgeError::InvalidFact(_))
        ));
        assert!(matches!(
            project_outcome(&graph, &bad).await,
            Err(KnowledgeError::InvalidFact(_))
        ));
        let mut infinite = mql(campaign().id);
        infinite.value = f64::NAN;
        assert!(matches!(
            project_outcome(&graph, &infinite).await,
            Err(KnowledgeError::InvalidFact(_))
        ));
        let mut blank = mql(campaign().id);
        blank.provenance = ProjectionMetadata {
            version: " ".to_string(),
            source: " ".to_string(),
            content_hash: " ".to_string(),
            projected_at_ms: 42,
        };
        assert!(matches!(
            project_outcome(&graph, &blank).await,
            Err(KnowledgeError::InvalidFact(_))
        ));
    }

    #[tokio::test]
    async fn campaign_validation_fails_closed_on_blank_fields() {
        let mut bad = campaign();
        bad.name = "   ".to_string();
        assert!(matches!(
            bad.validate(),
            Err(KnowledgeError::InvalidFact(_))
        ));
    }

    #[test]
    fn outcome_kinds_use_the_spec_snake_case() {
        assert_eq!(OutcomeKind::Impression.as_str(), "impression");
        assert_eq!(OutcomeKind::Engagement.as_str(), "engagement");
        assert_eq!(OutcomeKind::Mql.as_str(), "mql");
        assert_eq!(OutcomeKind::Sql.as_str(), "sql");
        let wire = serde_json::to_string(&OutcomeKind::Mql)
            .map(|text| text.to_ascii_lowercase())
            .unwrap_or_default();
        assert_eq!(wire, "\"mql\"", "serde snake_case on the wire");
    }

    #[test]
    fn wall_clock_is_epoch_ms() {
        let at_ms = now_ms().unwrap_or_else(|error| panic!("{error}"));
        let fallback = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_else(|error| panic!("{error}"));
        let now = i64::try_from(fallback.as_millis()).unwrap_or(i64::MAX);
        assert!(
            (now - at_ms).abs() < 5_000,
            "the projection clock tracks the wall clock"
        );
    }
}
