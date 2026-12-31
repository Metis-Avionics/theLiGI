//! The real RDF/SPARQL semantic graph authority for theLiGI.
//!
//! [`SemanticGraphBackend`] replaces the former `DashMap` stub for the semantic
//! store. It owns:
//!
//! * a real `oxigraph::store::Store` — the RDF authority (`StoreRole::SemanticGraph`);
//! * a theSix cache ladder built like `daf_six::native_cache()`, with the L0..L4
//!   rungs left as the theSix stubs and the L5 rung replaced by the real
//!   `thesix::L5OxigraphBackend` (`BackendKind::Oxigraph`, byte codec through
//!   `thesix::ByteValue`). The L5 rung carries its own `oxigraph::store::Store`,
//!   separate from the authority store above.
//!
//! # RDF layout (the vocabulary the ingest wave should align with)
//!
//! * Content triple (default graph): `<subject IRI> <predicate IRI> <object term>`.
//!   Subject IRI: `tag:theligi:subject/<percent-encoded fact.subject>` (or the
//!   subject string as-is when it already starts with the `tag:theligi:` root).
//!   Predicate IRI: `tag:theligi:p/<percent-encoded predicate>`. Object term: a
//!   `tag:theligi:`-rooted IRI when the object string starts with that root (a
//!   graph edge), else a literal typed `xsd:integer`/`xsd:double` when the string
//!   parses as one, else a plain string literal. Literal round-trips are exact:
//!   oxigraph keeps the lexical form, so the annotated string is what a decode
//!   reads back.
//! * Fact node: `tag:theligi:facts/<uuid>` carrying the exact-string record and
//!   all provenance: `tag:theligi:p/subject`, `predicate`, `object`, `version`,
//!   `source`, `content_hash`, and `projected_at_ms` (typed `xsd:integer`).
//!   `get_fact` decodes a fact from these annotations; the content triple is the
//!   queryable statement.
//!
//! # What the theSix ladder carries
//!
//! * `<fact id uuid string>` — `FactCacheValue(DafCacheValue::Plain(json bytes))`
//!   of the whole [`ProjectedFact`]. `Plain` is the unsigned, non-sensitive
//!   projection; a future PQC keyring would store `Signed`/`Sealed` values
//!   instead, and the decode helper below already treats any non-`Plain` variant
//!   as a miss and falls back to the RDF authority.
//! * `sparql-result:<blake3 hex of the query string>` — the solution-row list of
//!   a repeated deterministic SELECT (the documented result cache). Every
//!   `put_fact` invalidates every tracked result key, so a cached result never
//!   outlives the graph state it was produced from. A *failed* invalidation
//!   retains the key for retry by the next `put_fact` instead of untracking it;
//!   [`SemanticGraphBackend::stale_result_cache_len`] reports how many keys are
//!   retained and possibly stale.
//!
//! # Write-gate invariants
//!
//! * Fact fields are length-capped (`crate::MAX_FACT_LENGTHS`) and a subject
//!   may not verbatim-use `tag:theligi:subject/` (`crate::RESERVED_SUBJECT_PREFIX`):
//!   the envelope re-roots free-form subjects there automatically, so a verbatim
//!   use would be silently re-decoded by [`fact_from_row`] on a later read.
//! * Query decoding is budgeted: a SELECT streaming more than
//!   [`MAX_QUERY_ROWS`] solutions or decoding past its per-query wall-clock
//!   budget fails closed on `sparql result budget exceeded`, and a row whose
//!   `id`/`fact` binding does not decode inside the facts namespace falls back
//!   to the blake3 row-identity sentinel (row facts are query projections, not
//!   write-authoritative records).
//!
//! `HelixDB` (the operational graph authority) remains the `DashMap` stand-in behind
//! `DualStoreProjection` for now; see the `helixdb_backend` notes.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use daf_six::{DafCacheValue, cache_context};
use dashmap::DashMap;
use oxigraph::model::vocab::xsd;
use oxigraph::model::{GraphName, Literal, NamedNode, Quad, Term};
use oxigraph::sparql::{QueryResults, SparqlEvaluator};
use oxigraph::store::Store;
use uuid::Uuid;

use crate::{
    KnowledgeError, KnowledgeId, KnowledgeStore, ProjectedFact, ProjectionMetadata, Result,
    StoreRole,
};

pub mod vocabulary {
    //! The RDF/SPARQL vocabulary this backend writes (`tag:theligi:` root).
    //!
    //! Predicate strings follow spec `@specs/SPEC.toml [knowledge.relationships]`
    //! naming (snake case, e.g. `performed`, `caused`); attribute predicates also
    //! use snake case (`outcome_kind`, `occurred_at_ms`, ...).

    /// IRI root every node and predicate of this backend lives under.
    pub const NS: &str = "tag:theligi:";
    /// Subject node for a fact whose `subject` string is not itself an IRI root
    /// member: `subject` is `%`-encoded behind this prefix.
    ///
    /// Aliased from [`crate::RESERVED_SUBJECT_PREFIX`], which is the single
    /// source of truth for this prefix: the same string is the fact-write gate
    /// that rejects verbatim use of it (a verbatim subject would be silently
    /// re-decoded by `fact_from_row` on a later read).
    pub const SUBJECT_NS: &str = crate::RESERVED_SUBJECT_PREFIX;
    /// Predicate IRI for a fact predicate string: `%`-encoded behind this prefix.
    pub const PREDICATE_NS: &str = "tag:theligi:p/";
    /// Per-fact annotation node: the fact UUID (hyphenated, lowercase).
    pub const FACT_NS: &str = "tag:theligi:facts/";

    /// Fact-node annotation: the exact fact subject string.
    pub const P_SUBJECT: &str = "tag:theligi:p/subject";
    /// Fact-node annotation: the exact fact predicate string.
    pub const P_PREDICATE: &str = "tag:theligi:p/predicate";
    /// Fact-node annotation: the exact fact object string.
    pub const P_OBJECT: &str = "tag:theligi:p/object";
    /// Provenance: projection version.
    pub const P_VERSION: &str = "tag:theligi:p/version";
    /// Provenance: projection source.
    pub const P_SOURCE: &str = "tag:theligi:p/source";
    /// Provenance: content hash (hex).
    pub const P_CONTENT_HASH: &str = "tag:theligi:p/content_hash";
    /// Provenance: projection wall clock in milliseconds (typed `xsd:integer`).
    pub const P_PROJECTED_AT_MS: &str = "tag:theligi:p/projected_at_ms";

    /// Ladder namespace for cached SELECT solution rows; the key is this prefix
    /// plus the blake3 hex of the query string.
    pub const QUERY_RESULT_PREFIX: &str = "sparql-result:";
}

/// Maximum number of solution rows one query may decode: a SELECT streaming
/// more than this fails closed on the typed `sparql result budget exceeded`
/// error instead of materializing an unbounded row list.
const MAX_QUERY_ROWS: usize = 10_000;

/// Wall-clock decoding budget per query, checked opportunistically per
/// solution (deterministic enough for budget enforcement).
const MAX_QUERY_DURATION: Duration = Duration::from_secs(5);

/// The per-query budget rule shared by the row cap and the wall-clock
/// deadline (`run_query` checks it before decoding each solution).
#[must_use]
fn budget_exceeded(started: Instant, rows: usize) -> bool {
    rows >= MAX_QUERY_ROWS || started.elapsed() > MAX_QUERY_DURATION
}

/// One SPARQL answer row: variable name (without `?`) → term JSON value.
///
/// `SELECT`/`CONSTRUCT`-free writer convention: IRIs and literals are JSON
/// strings (the lexical value for literals), unbound variables are omitted, and
/// an `ASK` answer is a single row `{"value": true|false}`.
pub type SparqlSolutionRow = HashMap<String, serde_json::Value>;

/// The theSix ladder value for this backend.
///
/// A local newtype around [`DafCacheValue`] is required by the orphan rule: the
/// real L5 rung demands a byte codec (`thesix::ByteValue`) and `DafCacheValue`
/// implements none, while a foreign-trait-for-foreign-type impl would violate
/// coherence. The codec embeds the full `DafCacheValue` (variant included) as
/// JSON, so `Plain`, and once a keyring exists `Signed`/`Sealed`, ride the
/// durable RDF rung unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct FactCacheValue(pub DafCacheValue);

impl From<DafCacheValue> for FactCacheValue {
    fn from(inner: DafCacheValue) -> Self {
        Self(inner)
    }
}

impl thesix::ByteValue for FactCacheValue {
    fn encode_bytes(&self) -> std::result::Result<Vec<u8>, thesix::CacheError> {
        serde_json::to_vec(&self.0).map_err(|_| thesix::CacheError::SerializationFailed)
    }

    fn decode_bytes(bytes: &[u8]) -> std::result::Result<Self, thesix::CacheError> {
        serde_json::from_slice(bytes)
            .map(Self)
            .map_err(|_| thesix::CacheError::SerializationFailed)
    }
}

/// `thesix::CacheManager` ladder for facts and query results, `StrictPolicy`,
/// L0..L4 theSix stub rungs, real L5 oxigraph rung.
pub type FactLadder = thesix::CacheManager<String, FactCacheValue, thesix::StrictPolicy>;

/// Ladder accessors mirroring `DafCacheExt` (`daf_get`/`daf_set`/...), provided
/// here because the extension trait in `daf-six` is implemented only for the
/// `DafCache` alias (`V = DafCacheValue`), and the real L5 rung requires this
/// local byte-codec newtype instead.
#[async_trait::async_trait]
pub trait FactLadderExt: Send + Sync {
    /// Read a value; the theSix miss sentinel becomes `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Returns a [`KnowledgeError::Backend`] for any ladder error other than a miss.
    async fn fact_get(&self, key: &str) -> Result<Option<FactCacheValue>>;

    /// Write a value under the internal identity context.
    ///
    /// # Errors
    ///
    /// Returns a [`KnowledgeError::Backend`] when the ladder refuses the write.
    async fn fact_set(&self, key: &str, value: FactCacheValue) -> Result<()>;

    /// Drop the cached entry (idempotent; safe for unknown keys).
    ///
    /// # Errors
    ///
    /// Returns a [`KnowledgeError::Backend`] when control-plane state cannot be
    /// updated.
    async fn fact_invalidate(&self, key: &str) -> Result<()>;

    /// Read the control-plane generation counter for `key` (0 = never set).
    ///
    /// # Errors
    ///
    /// Returns a [`KnowledgeError::Backend`] when control-plane state cannot be
    /// read.
    async fn fact_generation(&self, key: &str) -> Result<u64>;
}

#[async_trait::async_trait]
impl FactLadderExt for FactLadder {
    async fn fact_get(&self, key: &str) -> Result<Option<FactCacheValue>> {
        let ctx = cache_context();
        match self.get(&key.to_string(), &ctx).await {
            Ok(value) => Ok(value),
            Err(thesix::CacheError::Miss) => Ok(None),
            Err(error) => Err(KnowledgeError::Backend(format!(
                "thesix ladder get failed: {error}"
            ))),
        }
    }

    async fn fact_set(&self, key: &str, value: FactCacheValue) -> Result<()> {
        let ctx = cache_context();
        self.set(&key.to_string(), value, &ctx)
            .await
            .map_err(|error| KnowledgeError::Backend(format!("thesix ladder set failed: {error}")))
    }

    async fn fact_invalidate(&self, key: &str) -> Result<()> {
        let ctx = cache_context();
        self.invalidate(&key.to_string(), &ctx)
            .await
            .map_err(|error| {
                KnowledgeError::Backend(format!("thesix ladder invalidate failed: {error}"))
            })
    }

    async fn fact_generation(&self, key: &str) -> Result<u64> {
        let ctx = cache_context();
        let generation = self
            .generation(&key.to_string(), &ctx)
            .await
            .map_err(|error| {
                KnowledgeError::Backend(format!("thesix ladder generation read failed: {error}"))
            })?;
        Ok(generation.0)
    }
}

/// Build the ladder exactly like `daf_six::native_cache()`, with the L5 rung
/// swapped from the stub to the real oxigraph-backed tier.
fn build_ladder() -> Result<Arc<FactLadder>> {
    let l5 = thesix::L5OxigraphBackend::<FactCacheValue>::new().map_err(|error| {
        KnowledgeError::Backend(format!("thesix L5 oxigraph rung unavailable: {error}"))
    })?;
    let tiers: Vec<Arc<dyn thesix::CacheTier<FactCacheValue>>> = vec![
        Arc::new(thesix::L0Stub::<FactCacheValue>::new()),
        Arc::new(thesix::L1Stub::<FactCacheValue>::new()),
        Arc::new(thesix::L2Stub::<FactCacheValue>::new()),
        Arc::new(thesix::L3Stub::<FactCacheValue>::new()),
        Arc::new(thesix::L4Stub::<FactCacheValue>::new()),
        Arc::new(l5),
    ];
    let pool = thesix::MemoryPool::<FactCacheValue>::new(4096).map_err(|error| {
        KnowledgeError::Backend(format!("thesix memory pool unavailable: {error}"))
    })?;
    Ok(Arc::new(thesix::CacheManager::new(
        thesix::StrictPolicy,
        thesix::Cachelito::new(),
        thesix::TierRegistry::new(),
        tiers,
        pool,
    )))
}

fn map_store_error(stage: &str, error: impl std::fmt::Display) -> KnowledgeError {
    KnowledgeError::Backend(format!("oxigraph {stage} failed: {error}"))
}

fn map_query_error(error: impl std::fmt::Display) -> KnowledgeError {
    KnowledgeError::Backend(format!("SPARQL evaluation error: {error}"))
}

/// Percent-encode a string into IRI path characters. Every byte outside
/// `[A-Za-z0-9._~/-]` becomes `%XY`; `/` is kept raw so structured subjects
/// (`campaign/<uuid>`) stay readable, and because our encoder never emits a bare
/// `%`, the encoding is unambiguous and exactly reversible.
fn subject_component_encode(input: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'~' | b'-' | b'/' => {
                out.push(byte as char);
            }
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

/// Reverse [`subject_component_encode`]. Our encoder never emits a bare `%`, so
/// every `%` seen here introduces a `%XY` pair; invalid `XY` pairs cannot occur
/// in encoder output and are passed through verbatim for totality.
fn subject_component_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = bytes
                .get(index + 1)
                .and_then(|&digit| (digit as char).to_digit(16));
            let low = bytes
                .get(index + 2)
                .and_then(|&digit| (digit as char).to_digit(16));
            if let (Some(high), Some(low)) = (high, low) {
                let byte = high * 16 + low;
                if let Ok(byte) = u8::try_from(byte) {
                    out.push(byte);
                    index += 3;
                    continue;
                }
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    match String::from_utf8(out) {
        Ok(text) => text,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    }
}

/// The subject IRI for a fact subject string: pass-through when the subject is
/// already rooted at [`vocabulary::NS`], else a percent-encoded node under
/// [`vocabulary::SUBJECT_NS`].
fn subject_named_node(subject: &str) -> Result<NamedNode> {
    if subject.starts_with(vocabulary::NS) {
        return NamedNode::new(subject.to_string())
            .map_err(|error| map_store_error("subject IRI", error));
    }
    NamedNode::new(format!(
        "{}{}",
        vocabulary::SUBJECT_NS,
        subject_component_encode(subject)
    ))
    .map_err(|error| map_store_error("subject IRI", error))
}

/// The predicate IRI for a fact predicate string.
fn predicate_named_node(predicate: &str) -> Result<NamedNode> {
    NamedNode::new(format!(
        "{}{}",
        vocabulary::PREDICATE_NS,
        subject_component_encode(predicate)
    ))
    .map_err(|error| map_store_error("predicate IRI", error))
}

/// The fact annotation node for a fact id.
fn fact_node_named_node(id: &KnowledgeId) -> Result<NamedNode> {
    NamedNode::new(format!("{}{id}", vocabulary::FACT_NS))
        .map_err(|error| map_store_error("fact node IRI", error))
}

/// The object literal for the fact-node annotation: typed by the same rule as
/// the content edge, but always a literal (exact lexical round-trip).
fn object_literal(object: &str) -> Literal {
    literal_from_string(object)
}

/// The object term for the content triple: a `tag:theligi:`-rooted IRI when the
/// object string names one of our nodes (a graph edge), else a literal.
fn object_term(object: &str) -> Result<Term> {
    if object.starts_with(vocabulary::NS) {
        return Ok(Term::NamedNode(
            NamedNode::new(object.to_string())
                .map_err(|error| map_store_error("object IRI", error))?,
        ));
    }
    Ok(Term::Literal(literal_from_string(object)))
}

fn literal_from_string(object: &str) -> Literal {
    if object.parse::<i64>().is_ok() {
        return Literal::new_typed_literal(object.to_string(), xsd::INTEGER);
    }
    if object.parse::<f64>().is_ok_and(f64::is_finite) {
        return Literal::new_typed_literal(object.to_string(), xsd::DOUBLE);
    }
    Literal::new_simple_literal(object.to_string())
}

fn plain_literal(value: &str) -> Literal {
    Literal::new_simple_literal(value.to_string())
}

/// Every triple this backend writes for `fact`: the content triple plus the
/// fact-node annotations (exact fact strings and full provenance).
fn fact_quads(fact: &ProjectedFact) -> Result<Vec<Quad>> {
    let subject = subject_named_node(&fact.subject)?;
    let predicate = predicate_named_node(&fact.predicate)?;
    let object = object_term(&fact.object)?;
    let node = fact_node_named_node(&fact.id)?;
    Ok(vec![
        Quad::new(subject, predicate, object, GraphName::DefaultGraph),
        Quad::new(
            node.clone(),
            NamedNode::new_unchecked(vocabulary::P_SUBJECT),
            plain_literal(&fact.subject),
            GraphName::DefaultGraph,
        ),
        Quad::new(
            node.clone(),
            NamedNode::new_unchecked(vocabulary::P_PREDICATE),
            plain_literal(&fact.predicate),
            GraphName::DefaultGraph,
        ),
        Quad::new(
            node.clone(),
            NamedNode::new_unchecked(vocabulary::P_OBJECT),
            object_literal(&fact.object),
            GraphName::DefaultGraph,
        ),
        Quad::new(
            node.clone(),
            NamedNode::new_unchecked(vocabulary::P_VERSION),
            plain_literal(&fact.metadata.version),
            GraphName::DefaultGraph,
        ),
        Quad::new(
            node.clone(),
            NamedNode::new_unchecked(vocabulary::P_SOURCE),
            plain_literal(&fact.metadata.source),
            GraphName::DefaultGraph,
        ),
        Quad::new(
            node.clone(),
            NamedNode::new_unchecked(vocabulary::P_CONTENT_HASH),
            plain_literal(&fact.metadata.content_hash),
            GraphName::DefaultGraph,
        ),
        Quad::new(
            node,
            NamedNode::new_unchecked(vocabulary::P_PROJECTED_AT_MS),
            Literal::new_typed_literal(fact.metadata.projected_at_ms.to_string(), xsd::INTEGER),
            GraphName::DefaultGraph,
        ),
    ])
}

/// A deterministic `SELECT` result row is projected to a fact-shaped row
/// (`ProjectedFact`). The convention, driven by the first bound variable of
/// each group (all values are JSON strings):
///
/// * `id`: `fact`/`id` binding — decoded to a *stored* fact id only when the
///   binding is a `tag:theligi:facts/<uuid>` IRI that parses inside the facts
///   namespace (see [`decode_fact_id`]). Anything else — bare UUID literals,
///   foreign IRIs, malformed tails — falls back to the blake3 row-identity
///   sentinel below. A row is a **query projection, not a write-authoritative
///   record**: accepting a caller-steerable id would let a `put_fact` of this
///   row (carrying fake sentinel provenance) overwrite a different stored
///   fact.
/// * row-identity sentinel: blake3 of the canonical row bytes; it identifies
///   *the row itself*, is derived only from the store's own answer bytes, and
///   is never taken from a bound term, so it cannot be steered onto an
///   existing fact id. Row facts carrying it are projections, not facts.
/// * `subject`: `subject`/`s` binding — a `tag:theligi:subject/...` IRI
///   percent-decodes to the original subject string, other strings pass through.
/// * `predicate`: `predicate`/`p` — a `tag:theligi:p/...` IRI decodes to the
///   original predicate string, other strings pass through.
/// * `object`: `object`/`o`/`term`/`value` — the value as written (an
///   `tag:theligi:`-rooted string for edges, else the literal's lexical value).
/// * metadata: row sentinels only — `source` marks the projection
///   (`theligi-knowledge::sparql_row`), `content_hash` is the canonical row
///   digest and `projected_at_ms` is 0. These are **not** provenance; the real
///   provenance only lives on fact-node reads.
///
/// The mapping is deliberately lenient: a query that does not bind a subject
/// yields a row with empty fields, which is fine because
/// `ProjectedFact::validate` is a write gate, not a read gate.
fn fact_from_row(row: &SparqlSolutionRow) -> ProjectedFact {
    const ID_VARS: &[&str] = &["fact", "id"];
    const SUBJECT_VARS: &[&str] = &["subject", "s"];
    const PREDICATE_VARS: &[&str] = &["predicate", "p"];
    const OBJECT_VARS: &[&str] = &["object", "o", "term", "value"];

    let canonical = row_canonical_bytes(row);
    let digest = blake3::hash(&canonical).to_hex().to_string();
    let mut identity_bytes = [0_u8; 16];
    identity_bytes.copy_from_slice(&blake3::hash(&canonical).as_bytes()[..16]);

    // Only a facts-namespace IRI may carry a stored fact id through the row;
    // every other binding — including bare UUID literals — falls back to the
    // blake3 row-identity sentinel, so a row fact can never be fed back
    // through `put_fact` to overwrite a different stored fact.
    let id = first_string(row, ID_VARS)
        .and_then(|value| decode_fact_id(value))
        .unwrap_or(Uuid::from_bytes(identity_bytes));

    let subject = first_string(row, SUBJECT_VARS)
        .map(|value| {
            value
                .strip_prefix(vocabulary::SUBJECT_NS)
                .map_or_else(|| value.clone(), subject_component_decode)
        })
        .unwrap_or_default();

    let predicate = first_string(row, PREDICATE_VARS)
        .map(|value| {
            value
                .strip_prefix(vocabulary::PREDICATE_NS)
                .map_or_else(|| value.clone(), subject_component_decode)
        })
        .unwrap_or_default();

    let object = first_string(row, OBJECT_VARS).cloned().unwrap_or_default();

    ProjectedFact {
        id,
        subject,
        predicate,
        object,
        metadata: ProjectionMetadata {
            // Sentinel metadata: a row fact is a query projection, not
            // write-authoritative provenance; `source` marks that fact shape
            // (`theligi-knowledge::sparql_row`) and `projected_at_ms` is 0.
            version: env!("CARGO_PKG_VERSION").to_string(),
            source: "theligi-knowledge::sparql_row".to_string(),
            content_hash: digest,
            projected_at_ms: 0,
        },
    }
}

fn first_string<'a>(row: &'a SparqlSolutionRow, variables: &[&str]) -> Option<&'a String> {
    variables.iter().find_map(|name| {
        row.get(*name).and_then(|value| match value {
            serde_json::Value::String(text) => Some(text),
            _ => None,
        })
    })
}

/// Fact-id decoding for the `id`/`fact` binding: **only** a
/// `tag:theligi:facts/<uuid>` IRI whose tail parses inside the facts namespace
/// may carry a stored fact id through a row.
///
/// Everything else — a bare UUID literal, an IRI outside the namespace, an
/// unparseable tail — must fall back to the row-identity sentinel: a bound
/// term has caller provenance, and handing a row such an id would let a
/// `put_fact` of the projection overwrite a different, stored fact.
fn decode_fact_id(value: &str) -> Option<KnowledgeId> {
    Uuid::parse_str(value.strip_prefix(vocabulary::FACT_NS)?).ok()
}

/// Canonical bytes for a row: sorted variable/value pairs, so row digests and
/// derived row identities do not depend on map iteration order.
fn row_canonical_bytes(row: &SparqlSolutionRow) -> Vec<u8> {
    let mut pairs: Vec<(String, String)> = row
        .iter()
        .map(|(name, value)| (name.clone(), value.to_string()))
        .collect();
    pairs.sort();
    let mut canonical = String::new();
    for (name, value) in pairs {
        canonical.push_str(&name);
        canonical.push('=');
        canonical.push_str(&value);
        canonical.push(';');
    }
    canonical.into_bytes()
}

/// The exact JSON value for an RDF term: IRI strings for IRIs, lexical values
/// for literals, `_:id` for blank nodes.
fn term_json_value(term: &Term) -> serde_json::Value {
    match term {
        Term::NamedNode(node) => serde_json::Value::String(node.as_str().to_string()),
        Term::BlankNode(node) => serde_json::Value::String(format!("{node}")),
        Term::Literal(literal) => serde_json::Value::String(literal.value().to_string()),
    }
}

/// The real RDF/SPARQL semantic authority. See the module docs for the RDF
/// layout and ladder contents.
pub struct SemanticGraphBackend {
    store: Store,
    ladder: Arc<FactLadder>,
    /// Result-cache key index (`sparql-result:*`), tracked when written so a
    /// fact projection can invalidate every cached query result. Mirrors the
    /// key-index pattern `HierarchicalCacheWrapper` uses for enumerability.
    result_keys: Arc<DashMap<String, ()>>,
    /// Tracked result-cache keys whose last invalidation *failed*: retained
    /// (never silently untracked) until a later `put_fact` invalidates them
    /// successfully, and surfaced through
    /// [`SemanticGraphBackend::stale_result_cache_len`].
    stale_keys: Arc<DashMap<String, ()>>,
}

impl SemanticGraphBackend {
    /// Build a backend with a fresh in-process authority store.
    ///
    /// # Errors
    ///
    /// Returns an error when the store, the L5 oxigraph rung, or the theSix
    /// ladder cannot be constructed.
    pub fn new() -> Result<Self> {
        let store = Store::new().map_err(|error| map_store_error("store construction", error))?;
        Self::with_store(store)
    }

    /// Build a backend over an existing authority store (used to decode facts
    /// from a graph this process did not write to the ladder).
    ///
    /// # Errors
    ///
    /// Returns an error when the L5 oxigraph rung or the theSix ladder cannot be
    /// constructed.
    pub fn with_store(store: Store) -> Result<Self> {
        Ok(Self {
            store,
            ladder: build_ladder()?,
            result_keys: Arc::new(DashMap::new()),
            stale_keys: Arc::new(DashMap::new()),
        })
    }

    /// ESCAPE HATCH — direct authority-store access. Writes through this
    /// handle bypass result-cache invalidation (and fact validation): a
    /// store-level write is invisible to the `sparql-result:*` ladder keys
    /// this backend tracks, so keep the write read-through-consistent by
    /// publishing via `put_fact` or invalidating those keys yourself.
    ///
    /// Kept public for read-only SPARQL/store-level inspection callers.
    #[doc(hidden)]
    #[must_use]
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The theSix ladder backing `get_fact` and the documented result cache.
    #[must_use]
    pub fn ladder(&self) -> &Arc<FactLadder> {
        &self.ladder
    }

    /// Number of tracked `sparql-result:*` keys whose last invalidation
    /// failed. Zero is the steady state (a successful `put_fact` invalidation
    /// removes every retained key); nonzero means at least one cached query
    /// result may outlive the graph state it was produced from — the key is
    /// retained so the next `put_fact` retries it instead of the stale entry
    /// going untracked.
    #[must_use]
    pub fn stale_result_cache_len(&self) -> usize {
        self.stale_keys.len()
    }

    /// Run a `SELECT`/`ASK` through the engine, returning one
    /// [`SparqlSolutionRow`] per solution, and serve repeats from the theSix
    /// ladder (`vocabulary::QUERY_RESULT_PREFIX` + blake3 hex of the query).
    ///
    /// A cached entry is invalidated by every `put_fact`, so a hit never
    /// outlives the graph state it was computed from; a failed invalidation
    /// retains the key for retry by the next `put_fact` and is visible through
    /// [`SemanticGraphBackend::stale_result_cache_len`]. A cache entry that no
    /// longer decodes is logged and re-run; a failure to *store* the cache
    /// entry is logged and the fresh result is returned without error, because
    /// a read must not fail on a projection-cache write.
    ///
    /// # Errors
    ///
    /// Fail-closed: an empty query is an error; SPARQL syntax and evaluation
    /// errors map to [`KnowledgeError::Backend`]; `CONSTRUCT`/`DESCRIBE` result
    /// kinds map to the typed [`KnowledgeError::QueryUnsupported`].
    pub async fn select_solutions(&self, query: &str) -> Result<Vec<SparqlSolutionRow>> {
        if query.trim().is_empty() {
            return Err(KnowledgeError::Backend("empty SPARQL query".to_string()));
        }
        let key = format!(
            "{}{}",
            vocabulary::QUERY_RESULT_PREFIX,
            blake3::hash(query.as_bytes()).to_hex()
        );

        if let Some(cached) = self.ladder.fact_get(&key).await? {
            match cached {
                FactCacheValue(DafCacheValue::Plain(bytes)) => {
                    match serde_json::from_slice::<Vec<SparqlSolutionRow>>(&bytes) {
                        Ok(rows) => return Ok(rows),
                        Err(error) => {
                            tracing::warn!(
                                key = %key,
                                error = %error,
                                "SPARQL result cache entry undecodable; re-running the query"
                            );
                        }
                    }
                }
                FactCacheValue(other) => {
                    tracing::warn!(
                        key = %key,
                        variant = ?other,
                        "SPARQL result cache entry is not a plain projection; re-running the query"
                    );
                }
            }
        }

        let rows = self.run_query(query)?;
        match serde_json::to_vec(&rows) {
            Ok(bytes) => {
                match self
                    .ladder
                    .fact_set(&key, FactCacheValue(DafCacheValue::Plain(bytes)))
                    .await
                {
                    Ok(()) => {
                        self.result_keys.insert(key, ());
                    }
                    Err(error) => {
                        tracing::warn!(
                            error = %error,
                            "failed to store the SPARQL result cache entry; the query path continues"
                        );
                    }
                }
            }
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "failed to encode the SPARQL result cache entry; the query path continues"
                );
            }
        }
        Ok(rows)
    }

    /// Run the query once through the oxigraph engine (uncached).
    fn run_query(&self, query: &str) -> Result<Vec<SparqlSolutionRow>> {
        let prepared = SparqlEvaluator::new()
            .parse_query(query)
            .map_err(|error| KnowledgeError::Backend(format!("invalid SPARQL query: {error}")))?;
        let results = prepared
            .on_store(&self.store)
            .execute()
            .map_err(map_query_error)?;
        match results {
            QueryResults::Solutions(solutions) => {
                // Budgeted decode (see `MAX_QUERY_ROWS`/`MAX_QUERY_DURATION`):
                // fail closed instead of materializing an unbounded row list.
                let started = Instant::now();
                let mut rows = Vec::new();
                for solution in solutions {
                    if budget_exceeded(started, rows.len()) {
                        return Err(KnowledgeError::Backend(
                            "sparql result budget exceeded".to_string(),
                        ));
                    }
                    let solution = solution.map_err(map_query_error)?;
                    let mut values = SparqlSolutionRow::new();
                    for (variable, term) in solution.iter() {
                        values.insert(variable.as_str().to_string(), term_json_value(term));
                    }
                    rows.push(values);
                }
                Ok(rows)
            }
            QueryResults::Boolean(answer) => Ok(vec![HashMap::from([(
                "value".to_string(),
                serde_json::Value::Bool(answer),
            )])]),
            // CONSTRUCT/DESCRIBE return a graph, not solution rows; fail-closed
            // on the typed variant the existing callers already handle.
            QueryResults::Graph(_) => {
                Err(KnowledgeError::QueryUnsupported(StoreRole::SemanticGraph))
            }
        }
    }

    /// Decode a fact strictly from its fact-node annotations (`get_fact`'s
    /// authority fallback; uncached so fact reads do not pollute the query
    /// result cache).
    fn read_fact_from_store(&self, id: &KnowledgeId) -> Result<Option<ProjectedFact>> {
        let node = fact_node_named_node(id)?;
        let node_iri = node.as_str();
        let query = format!(
            "SELECT ?subject ?predicate ?object ?version ?source ?content_hash \
             ?projected_at_ms WHERE {{ \
             <{node_iri}> <{}> ?subject ; <{}> ?predicate ; <{}> ?object . \
             OPTIONAL {{ <{node_iri}> <{}> ?version }} \
             OPTIONAL {{ <{node_iri}> <{}> ?source }} \
             OPTIONAL {{ <{node_iri}> <{}> ?content_hash }} \
             OPTIONAL {{ <{node_iri}> <{}> ?projected_at_ms }} }}",
            vocabulary::P_SUBJECT,
            vocabulary::P_PREDICATE,
            vocabulary::P_OBJECT,
            vocabulary::P_VERSION,
            vocabulary::P_SOURCE,
            vocabulary::P_CONTENT_HASH,
            vocabulary::P_PROJECTED_AT_MS,
        );
        let prepared = SparqlEvaluator::new()
            .parse_query(&query)
            .map_err(|error| {
                KnowledgeError::Backend(format!("fact lookup query is not valid SPARQL: {error}"))
            })?;
        let results = prepared
            .on_store(&self.store)
            .execute()
            .map_err(map_query_error)?;
        let QueryResults::Solutions(mut solutions) = results else {
            return Err(KnowledgeError::Backend(
                "fact lookup unexpectedly did not return solutions".to_string(),
            ));
        };
        match solutions.next() {
            Some(found) => {
                let solution = found.map_err(map_query_error)?;
                let mut row = SparqlSolutionRow::new();
                for (variable, term) in solution.iter() {
                    row.insert(variable.as_str().to_string(), term_json_value(term));
                }
                decode_fact_node_row(id, &row).map(Some)
            }
            None => Ok(None),
        }
    }

    /// Invalidate every tracked `sparql-result:*` ladder key.
    ///
    /// Read-path hygiene: the RDF write has already committed to the
    /// authority, so a failed invalidation is never propagated to the
    /// `put_fact` caller. On success the key is untracked; on failure the key
    /// is **retained** — it stays tracked (and in
    /// [`SemanticGraphBackend::stale_result_cache_len`]) so the next
    /// `put_fact` retries it instead of leaving a potentially stale cache
    /// entry untracked. Returns the number of retained keys.
    async fn invalidate_result_cache(&self) -> usize {
        let retained = invalidate_tracked_results(
            self.ladder.as_ref(),
            self.result_keys.as_ref(),
            self.stale_keys.as_ref(),
        )
        .await;
        if retained > 0 {
            tracing::warn!(
                retained = retained,
                "failed to invalidate the retained SPARQL result cache entries"
            );
        }
        retained
    }
}

/// The `FactLadderExt`-generic core of
/// [`SemanticGraphBackend::invalidate_result_cache`]: invalidates every
/// tracked `sparql-result:*` key, untracking it (and clearing its stale
/// marker) on success and **retaining** it — plus recording it in
/// `stale_keys` — on failure, so the retry happens on the next `put_fact`.
///
/// Returns the number of keys that failed to invalidate (and are retained).
async fn invalidate_tracked_results(
    ladder: &impl FactLadderExt,
    result_keys: &DashMap<String, ()>,
    stale_keys: &DashMap<String, ()>,
) -> usize {
    let keys: Vec<String> = result_keys
        .iter()
        .map(|entry| entry.key().clone())
        .collect();
    let mut retained = 0_usize;
    for key in keys {
        match ladder.fact_invalidate(&key).await {
            Ok(()) => {
                result_keys.remove(&key);
                stale_keys.remove(&key);
            }
            Err(error) => {
                tracing::warn!(
                    key = %key,
                    error = %error,
                    "failed to invalidate a SPARQL result cache entry; the key is retained until the next put_fact retries it"
                );
                stale_keys.insert(key, ());
                retained += 1;
            }
        }
    }
    retained
}

/// Decode a fact from a fact-node annotation row. Strict: a row missing any
/// required field means the node is corrupt and the read fails closed.
fn decode_fact_node_row(id: &KnowledgeId, row: &SparqlSolutionRow) -> Result<ProjectedFact> {
    let required = |name: &str| -> Result<String> {
        match row.get(name) {
            Some(serde_json::Value::String(value)) => Ok(value.clone()),
            Some(other) => Err(KnowledgeError::Backend(format!(
                "fact node {} has a corrupted {name} annotation: {other}",
                fact_node_iri(id)
            ))),
            None => Err(KnowledgeError::Backend(format!(
                "fact node {} is missing its {name} annotation",
                fact_node_iri(id)
            ))),
        }
    };
    let subject = required("subject")?;
    let predicate = required("predicate")?;
    let object = required("object")?;
    let version = required("version")?;
    let source = required("source")?;
    let content_hash = required("content_hash")?;
    let projected_at_ms: i64 = required("projected_at_ms")?.parse().map_err(|error| {
        KnowledgeError::Backend(format!(
            "fact node {} has a corrupted projected_at_ms annotation: {error}",
            fact_node_iri(id)
        ))
    })?;
    if content_hash.trim().is_empty() || version.trim().is_empty() || source.trim().is_empty() {
        return Err(KnowledgeError::Backend(format!(
            "fact node {} carries incomplete provenance",
            fact_node_iri(id)
        )));
    }
    let fact = ProjectedFact {
        id: id.to_owned(),
        subject,
        predicate,
        object,
        metadata: ProjectionMetadata {
            version,
            source,
            content_hash,
            projected_at_ms,
        },
    };
    fact.validate()?;
    Ok(fact)
}

/// The fact-node IRI as text (error rendering only).
fn fact_node_iri(id: &KnowledgeId) -> String {
    format!("{}{id}", vocabulary::FACT_NS)
}

#[async_trait::async_trait]
impl KnowledgeStore for SemanticGraphBackend {
    fn role(&self) -> StoreRole {
        StoreRole::SemanticGraph
    }

    /// Write a fact as RDF + mirror its exact JSON into the theSix ladder.
    ///
    /// The store write is one transaction: the previous fact's quads (read from
    /// the authority first) are removed and the new quads are inserted.
    /// RDF statement identity means two facts that share an identical
    /// `(subject, predicate, object)` collapse to one content triple; removing
    /// or replacing one removes that shared statement for both. The ladder
    /// record stays per-fact.
    ///
    /// Every cached `sparql-result:*` entry is invalidated after the write. A
    /// failed invalidation is logged with its retained-key count and the key
    /// is retained (never silently untracked) for retry by the next write;
    /// [`SemanticGraphBackend::stale_result_cache_len`] reports the retained
    /// count.
    ///
    /// # Errors
    ///
    /// Invalid facts fail validation first; a store or ladder failure returns a
    /// [`KnowledgeError::Backend`].
    async fn put_fact(&self, fact: &ProjectedFact) -> Result<()> {
        fact.validate()?;
        let previous = self.read_fact_from_store(&fact.id)?;
        let quads = fact_quads(fact)?;

        let mut transaction = self
            .store
            .start_transaction()
            .map_err(|error| map_store_error("transaction start", error))?;
        if let Some(previous) = &previous {
            for quad in fact_quads(previous)? {
                transaction.remove(&quad);
            }
        }
        for quad in &quads {
            transaction.insert(quad);
        }
        transaction
            .commit()
            .map_err(|error| map_store_error("transaction commit", error))?;

        let key = fact.id.to_string();
        let encoded = serde_json::to_vec(fact).map_err(|error| {
            KnowledgeError::Backend(format!("fact JSON encoding failed: {error}"))
        })?;
        self.ladder
            .fact_set(&key, FactCacheValue(DafCacheValue::Plain(encoded)))
            .await?;
        let retained = self.invalidate_result_cache().await;
        if retained > 0 {
            tracing::warn!(
                retained = retained,
                "put_fact committed but SPARQL result-cache invalidation failed for some keys; they are retained (possibly stale) and reported by stale_result_cache_len() until the next put_fact retries them"
            );
        }
        Ok(())
    }

    /// Read a fact: the theSix ladder first (which in the steady state serves
    /// from the L1 rung; the real L5 oxigraph rung takes over when the hot
    /// rungs are exhausted or unavailable), then strict decode from the RDF
    /// authority's fact-node annotations. A successful authority read warms the
    /// ladder back up.
    ///
    /// # Errors
    ///
    /// Ladder and SPARQL failures return [`KnowledgeError::Backend`].
    async fn get_fact(&self, id: &KnowledgeId) -> Result<Option<ProjectedFact>> {
        let key = id.to_string();
        match self.ladder.fact_get(&key).await? {
            Some(FactCacheValue(DafCacheValue::Plain(bytes))) => {
                match serde_json::from_slice::<ProjectedFact>(&bytes) {
                    Ok(fact) => return Ok(Some(fact)),
                    Err(error) => tracing::warn!(
                        id = %id,
                        error = %error,
                        "fact cache entry undecodable; falling back to the RDF authority"
                    ),
                }
            }
            Some(FactCacheValue(other)) => tracing::warn!(
                id = %id,
                variant = ?other,
                "fact cache entry is not a plain projection; falling back to the RDF authority"
            ),
            None => {}
        }

        let Some(fact) = self.read_fact_from_store(id)? else {
            return Ok(None);
        };
        if let Ok(encoded) = serde_json::to_vec(&fact) {
            let set = self
                .ladder
                .fact_set(&key, FactCacheValue(DafCacheValue::Plain(encoded)))
                .await;
            if let Err(error) = set {
                tracing::warn!(id = %id, error = %error, "failed to warm the fact ladder after an authority read");
            }
        }
        Ok(Some(fact))
    }

    /// Run a SPARQL query and decode each solution row into a fact-shaped row
    /// (see [`fact_from_row`]). Repeats of the same query string are served
    /// from the theSix result cache.
    ///
    /// # Errors
    ///
    /// Fail-closed on empty queries; syntax/evaluation errors are
    /// [`KnowledgeError::Backend`]; non-SELECT result kinds are
    /// [`KnowledgeError::QueryUnsupported`].
    async fn query(&self, query: &str) -> Result<Vec<ProjectedFact>> {
        if query.trim().is_empty() {
            return Err(KnowledgeError::Backend("empty SPARQL query".to_string()));
        }
        let rows = self.select_solutions(query).await?;
        Ok(rows.iter().map(fact_from_row).collect())
    }
}

#[cfg(test)]
#[allow(
    clippy::too_many_lines,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]
mod tests {
    use super::*;

    /// Field-wise fact comparison: `ProjectedFact` deliberately derives no
    /// `PartialEq` (the public contract grows nothing), so tests compare it by
    /// value through this helper.
    fn assert_facts_equal(lhs: &[ProjectedFact], rhs: &[ProjectedFact], message: &str) {
        assert_eq!(lhs.len(), rhs.len(), "{message}");
        for (left, right) in lhs.iter().zip(rhs.iter()) {
            assert_eq!(
                (left.id, &left.subject, &left.predicate, &left.object),
                (right.id, &right.subject, &right.predicate, &right.object),
                "{message}"
            );
            assert_eq!(
                (
                    &left.metadata.version,
                    &left.metadata.source,
                    &left.metadata.content_hash,
                    left.metadata.projected_at_ms
                ),
                (
                    &right.metadata.version,
                    &right.metadata.source,
                    &right.metadata.content_hash,
                    right.metadata.projected_at_ms
                ),
                "{message}"
            );
        }
    }

    fn metadata(source: &str) -> ProjectionMetadata {
        ProjectionMetadata {
            version: "test-version".to_string(),
            source: source.to_string(),
            content_hash: "test-content-hash".to_string(),
            projected_at_ms: 1_700_000_000_000,
        }
    }

    fn fact(id: Uuid, subject: &str, predicate: &str, object: &str) -> ProjectedFact {
        ProjectedFact {
            id,
            subject: subject.to_string(),
            predicate: predicate.to_string(),
            object: object.to_string(),
            metadata: metadata("unit-test"),
        }
    }

    #[tokio::test]
    async fn put_get_round_trip_including_provenance() {
        let backend = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        let id = Uuid::new_v4();
        backend
            .put_fact(&fact(id, "post/alice", "engagements", "1200"))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let loaded = backend
            .get_fact(&id)
            .await
            .unwrap_or_else(|error| panic!("{error}"))
            .unwrap_or_else(|| panic!("fact must round-trip"));
        assert_eq!(loaded.id, id);
        assert_eq!(loaded.subject, "post/alice");
        assert_eq!(loaded.predicate, "engagements");
        assert_eq!(loaded.object, "1200");
        assert_eq!(loaded.metadata.version, "test-version");
        assert_eq!(loaded.metadata.source, "unit-test");
        assert_eq!(loaded.metadata.content_hash, "test-content-hash");
        assert_eq!(loaded.metadata.projected_at_ms, 1_700_000_000_000);
    }

    #[tokio::test]
    async fn ladder_miss_falls_back_to_the_rdf_authority() {
        let store = Store::new().unwrap_or_else(|error| panic!("{error}"));
        let writer = SemanticGraphBackend::with_store(store.clone())
            .unwrap_or_else(|error| panic!("{error}"));
        let id = Uuid::new_v4();
        writer
            .put_fact(&fact(id, "identity/alice", "related_to", "topic/tea"))
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        // A second backend over the same store has an empty ladder: the read
        // must decode from the fact-node annotations.
        let reader =
            SemanticGraphBackend::with_store(store).unwrap_or_else(|error| panic!("{error}"));
        let loaded = reader
            .get_fact(&id)
            .await
            .unwrap_or_else(|error| panic!("{error}"))
            .unwrap_or_else(|| panic!("authority fallback must decode the fact"));
        assert_eq!(loaded.subject, "identity/alice");
        assert_eq!(loaded.predicate, "related_to");
        assert_eq!(loaded.object, "topic/tea");
        assert_eq!(loaded.metadata.content_hash, "test-content-hash");
    }

    #[tokio::test]
    async fn real_sparql_orders_numeric_objects() {
        let backend = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        for (subject, count) in [("post/a", "1200"), ("post/b", "800"), ("post/c", "5000")] {
            backend
                .put_fact(&fact(Uuid::new_v4(), subject, "engagements", count))
                .await
                .unwrap_or_else(|error| panic!("{error}"));
        }
        let query = "SELECT ?subject ?p ?term WHERE { ?subject ?p ?term FILTER(?p = <tag:theligi:p/engagements>) } ORDER BY DESC(?term)";
        let facts = backend
            .query(query)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(facts.len(), 3);
        let ordered: Vec<&str> = facts.iter().map(|row| row.object.as_str()).collect();
        assert_eq!(ordered, ["5000", "1200", "800"], "numeric ORDER BY DESC");
        assert_eq!(facts[2].subject, "post/b");
        assert_eq!(
            facts[2].predicate, "engagements",
            "the predicate IRI decodes back to the fact predicate"
        );
    }

    #[tokio::test]
    async fn repeated_query_is_served_from_the_ladder_until_invalidated() {
        let backend = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        backend
            .put_fact(&fact(Uuid::new_v4(), "post/a", "engagements", "5"))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let query = "SELECT ?term WHERE { ?s <tag:theligi:p/engagements> ?term }";
        let first = backend
            .query(query)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(first.len(), 1);

        // The side channel: the ladder holds exactly the rows that were
        // returned, under the documented key.
        let key = format!(
            "{}{}",
            vocabulary::QUERY_RESULT_PREFIX,
            blake3::hash(query.as_bytes()).to_hex()
        );
        let cached = backend
            .ladder()
            .fact_get(&key)
            .await
            .unwrap_or_else(|error| panic!("{error}"))
            .unwrap_or_else(|| panic!("the result entry must be readable"));
        let Some(FactCacheValue(DafCacheValue::Plain(bytes))) = Some(cached) else {
            panic!("result entries are plain projections");
        };
        let rows: Vec<SparqlSolutionRow> =
            serde_json::from_slice(&bytes).unwrap_or_else(|error| panic!("{error}"));
        let projected: Vec<ProjectedFact> = rows.iter().map(fact_from_row).collect();
        assert_facts_equal(
            &projected,
            &first,
            "cached rows must project to the returned facts",
        );

        // The second read is served from the ladder, not the engine: mutate the
        // authority store behind the ladder's back and the repeat still answers
        // from the cached rows.
        let mut bypass = fact_quads(&fact(Uuid::new_v4(), "post/a", "engagements", "999"))
            .unwrap_or_else(|error| panic!("{error}"));
        // Keep only the content triple for the graph-level write.
        bypass.truncate(1);
        for quad in bypass {
            backend
                .store()
                .insert(&quad)
                .unwrap_or_else(|error| panic!("{error}"));
        }
        let second = backend
            .query(query)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_facts_equal(&first, &second, "repeat reads must be deterministic");

        // A projection through this backend invalidates the entry, so the next
        // read observes the new graph state.
        backend
            .put_fact(&fact(Uuid::new_v4(), "post/a", "engagements", "1001"))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let third = backend
            .query(query)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(third.len(), 3, "invalidation must observe the new graph");
    }

    #[tokio::test]
    async fn put_fact_invalidates_cached_query_results() {
        let backend = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        let query = "SELECT ?term WHERE { ?s <tag:theligi:p/engagements> ?term }";
        let cold = backend
            .query(query)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(cold.is_empty());
        let key = format!(
            "{}{}",
            vocabulary::QUERY_RESULT_PREFIX,
            blake3::hash(query.as_bytes()).to_hex()
        );
        backend
            .put_fact(&fact(Uuid::new_v4(), "post/a", "engagements", "7"))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(
            backend
                .ladder()
                .fact_get(&key)
                .await
                .unwrap_or_else(|error| panic!("{error}"))
                .is_none(),
            "put_fact must invalidate every cached query result"
        );
        let warmed = backend
            .query(query)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(warmed.len(), 1);
        assert_eq!(warmed[0].object, "7");
    }

    #[tokio::test]
    async fn empty_and_unsupported_and_syntax_queries_fail_closed() {
        let backend = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        backend
            .put_fact(&fact(Uuid::new_v4(), "post/a", "engagements", "1"))
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        assert!(matches!(
            backend.query("").await,
            Err(KnowledgeError::Backend(_))
        ));
        assert!(matches!(
            backend.query("CONSTRUCT WHERE { ?s ?p ?o }").await,
            Err(KnowledgeError::QueryUnsupported(StoreRole::SemanticGraph))
        ));
        assert!(matches!(
            backend.query("SELEC ?x WHERE {").await,
            Err(KnowledgeError::Backend(_))
        ));
        let ask = backend
            .query("ASK WHERE { ?s ?p ?o }")
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(ask.len(), 1, "ASK answers one row");
    }

    #[tokio::test]
    async fn unicode_subjects_produce_valid_ir_is_and_are_queryable() {
        let backend = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        backend
            .put_fact(&fact(
                Uuid::new_v4(),
                "kategorie/straße 42",
                "engagements",
                "9",
            ))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let rows = backend
            .query("SELECT ?s ?term WHERE { ?s <tag:theligi:p/engagements> ?term }")
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].subject, "kategorie/straße 42");
        assert_eq!(rows[0].object, "9");
    }

    #[tokio::test]
    async fn replacing_a_fact_rewrites_its_triples() {
        let backend = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        let id = Uuid::new_v4();
        backend
            .put_fact(&fact(id, "post/a", "engagements", "1"))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let replacement = ProjectedFact {
            subject: "post/a".to_string(),
            predicate: "engagements".to_string(),
            object: "2".to_string(),
            ..fact(id, "post/a", "engagements", "1")
        };
        backend
            .put_fact(&replacement)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let loaded = backend
            .get_fact(&id)
            .await
            .unwrap_or_else(|error| panic!("{error}"))
            .unwrap_or_else(|| panic!("fact must survive replacement"));
        assert_eq!(loaded.object, "2");
        let rows = backend
            .query("SELECT ?term WHERE { ?s <tag:theligi:p/engagements> ?term }")
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(rows.len(), 1, "the old content triple must be gone");
        assert_eq!(rows[0].object, "2");
    }

    #[tokio::test]
    async fn dual_store_projection_composes_with_the_real_authority() {
        use crate::helixdb_backend::HelixDbBackend;
        use crate::projection::DualStoreProjection;
        let oxigraph = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        let composed = DualStoreProjection::new(oxigraph, HelixDbBackend::new());
        let id = Uuid::new_v4();
        composed
            .put_fact(&fact(id, "post/a", "engagements", "1200"))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let loaded = composed
            .get_fact(&id)
            .await
            .unwrap_or_else(|error| panic!("{error}"))
            .unwrap_or_else(|| panic!("the composition must serve the fact"));
        assert_eq!(loaded.subject, "post/a");
    }

    #[test]
    fn percent_encoding_round_trips_and_escapes_the_iri_forbidden() {
        for candidate in ["café/straße", "a%2Fb", "plain", "with space", "emoji-🎉"] {
            assert_eq!(
                subject_component_decode(&subject_component_encode(candidate)),
                candidate
            );
        }
        let encoded = subject_component_encode("a b");
        assert!(!encoded.contains(' '), "spaces must be escaped: {encoded}");
    }

    #[test]
    fn byte_value_codec_round_trips_the_daf_value() {
        let value = FactCacheValue(DafCacheValue::Plain(b"{}".to_vec()));
        let encoded: Vec<u8> =
            thesix::ByteValue::encode_bytes(&value).unwrap_or_else(|error| panic!("{error}"));
        let decoded: FactCacheValue =
            thesix::ByteValue::decode_bytes(&encoded).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(decoded, value);
    }

    #[test]
    fn vocabulary_constants_match_the_documented_layout() {
        assert_eq!(vocabulary::FACT_NS, "tag:theligi:facts/");
        assert_eq!(vocabulary::PREDICATE_NS, "tag:theligi:p/");
        assert_eq!(vocabulary::QUERY_RESULT_PREFIX, "sparql-result:");
        assert_eq!(
            vocabulary::SUBJECT_NS,
            crate::RESERVED_SUBJECT_PREFIX,
            "the envelope prefix used by the encoder and the prefix rejected by \
             the write gate must be the same string"
        );
        assert_eq!(vocabulary::SUBJECT_NS, "tag:theligi:subject/");
    }

    /// Ladder stub with an injectable per-key invalidation failure, so the
    /// retain-on-error branch of [`invalidate_tracked_results`] is testable
    /// without needing fault injection inside the real theSix ladder (whose
    /// success-path invalidation is always `Ok` in-process).
    struct FailingInvalidateLadder {
        fail_for: std::sync::Mutex<std::collections::HashSet<String>>,
    }

    #[async_trait::async_trait]
    impl FactLadderExt for FailingInvalidateLadder {
        async fn fact_get(&self, _key: &str) -> Result<Option<FactCacheValue>> {
            Ok(None)
        }

        async fn fact_set(&self, _key: &str, _value: FactCacheValue) -> Result<()> {
            Ok(())
        }

        async fn fact_invalidate(&self, key: &str) -> Result<()> {
            if self
                .fail_for
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(key)
            {
                Err(KnowledgeError::Backend(
                    "forced invalidation failure (ladder stub)".to_string(),
                ))
            } else {
                Ok(())
            }
        }

        async fn fact_generation(&self, _key: &str) -> Result<u64> {
            Ok(0)
        }
    }

    #[tokio::test]
    async fn failed_invalidation_retains_keys_and_the_stale_counter_reports_them() {
        // Real-ladder steady state: tracked *live* entries are not stale, and
        // a successful invalidation leaves the counter at zero.
        let backend = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        backend
            .put_fact(&fact(Uuid::new_v4(), "post/a", "engagements", "5"))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let query = "SELECT ?term WHERE { ?s <tag:theligi:p/engagements> ?term }";
        backend
            .query(query)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            backend.stale_result_cache_len(),
            0,
            "a tracked (live) cache entry is not stale"
        );
        backend
            .put_fact(&fact(Uuid::new_v4(), "post/a", "engagements", "6"))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            backend.stale_result_cache_len(),
            0,
            "a successful invalidation removes every tracked key"
        );

        // Retain-on-error branch, mocked at the `FactLadderExt` level.
        let ladder = FailingInvalidateLadder {
            fail_for: std::sync::Mutex::new(std::collections::HashSet::from([
                "sparql-result:stuck".to_string(),
            ])),
        };
        let result_keys = DashMap::new();
        let stale_keys = DashMap::new();
        result_keys.insert("sparql-result:stuck".to_string(), ());
        result_keys.insert("sparql-result:clean".to_string(), ());

        let retained = invalidate_tracked_results(&ladder, &result_keys, &stale_keys).await;
        assert_eq!(retained, 1, "only the forced failure is retained");
        assert!(
            result_keys.contains_key("sparql-result:stuck"),
            "a failed invalidation must RETAIN the key (retry on the next put_fact) \
             instead of untracking a possibly stale cache entry"
        );
        assert!(!result_keys.contains_key("sparql-result:clean"));
        assert_eq!(
            stale_keys.len(),
            1,
            "the side-channel counter counts retained keys"
        );

        // The retry: once the ladder heals, the next pass removes the key.
        ladder
            .fail_for
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        let retained = invalidate_tracked_results(&ladder, &result_keys, &stale_keys).await;
        assert_eq!(retained, 0, "the retained key is retried and succeeds");
        assert!(result_keys.is_empty());
        assert_eq!(
            stale_keys.len(),
            0,
            "the side-channel counter is zero once the retained key invalidates"
        );
    }

    #[test]
    fn query_budget_caps_rows_and_wall_clock() {
        let started = Instant::now();
        assert!(
            !budget_exceeded(started, 0),
            "a fresh query is inside its budget"
        );
        assert!(
            budget_exceeded(started, MAX_QUERY_ROWS),
            "the row cap fails closed"
        );
        let expired = started
            .checked_sub(MAX_QUERY_DURATION + Duration::from_millis(1))
            .expect("the wall clock allows the budget subtraction in tests");
        assert!(
            budget_exceeded(expired, 0),
            "the wall-clock deadline fails closed"
        );
    }

    #[tokio::test]
    async fn run_query_enforces_the_row_budget_on_large_solution_sets() {
        let backend = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        // 101 engagement facts: the cross product below yields 101 * 101 =
        // 10_201 solutions, one past the row budget.
        for index in 0..101_i64 {
            backend
                .put_fact(&fact(
                    Uuid::new_v4(),
                    &format!("post/{index}"),
                    "engagements",
                    "1",
                ))
                .await
                .unwrap_or_else(|error| panic!("{error}"));
        }
        let outcome = backend
            .query("SELECT ?a ?b WHERE { ?a ?p ?o . ?b ?p2 ?o2 }")
            .await;
        assert!(
            matches!(
                outcome,
                Err(KnowledgeError::Backend(message))
                    if message.contains("sparql result budget exceeded")
            ),
            "a SELECT streaming more than the row budget must fail closed"
        );
    }

    #[tokio::test]
    async fn verbatim_envelope_subjects_fail_the_write_gate_not_a_silent_mutation() {
        let backend = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
        let reserved = fact(
            Uuid::new_v4(),
            "tag:theligi:subject/verbatim",
            "engagements",
            "1",
        );
        assert!(matches!(
            reserved.validate(),
            Err(KnowledgeError::InvalidFact(_))
        ));
        assert!(
            matches!(
                backend.put_fact(&reserved).await,
                Err(KnowledgeError::InvalidFact(_))
            ),
            "the verbatim envelope subject must be rejected on write: the query \
             path would strip-and-decode it, silently mutating the subject"
        );
        // Nothing leaked into the graph: the round trip stops at the gate.
        let leaked = backend
            .query("SELECT ?s WHERE { ?s <tag:theligi:p/engagements> ?o }")
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(leaked.is_empty(), "a rejected fact must not be stored");

        // A free-form subject still round-trips exactly (it is re-rooted
        // under the reserved prefix by the envelope, never verbatim).
        let good = fact(Uuid::new_v4(), "verbatim", "engagements", "1");
        backend
            .put_fact(&good)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let loaded = backend
            .get_fact(&good.id)
            .await
            .unwrap_or_else(|error| panic!("{error}"))
            .unwrap_or_else(|| panic!("a free-form subject round-trips"));
        assert_eq!(loaded.subject, "verbatim");
    }

    proptest::proptest! {
        fn put_and_get_round_trip_for_arbitrary_facts(
            subject in "[a-zA-Z0-9_~./-]{1,24}",
            predicate in "[a-zA-Z0-9_~./-]{1,24}",
            object in "[a-zA-Z0-9_~./+-]{1,32}",
        ) {
            let rt = tokio::runtime::Runtime::new().unwrap_or_else(|error| panic!("{error}"));
            rt.block_on(async move {
                let backend = SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}"));
                let id = Uuid::new_v4();
                let fact = fact(id, &subject, &predicate, &object);
                fact.validate().unwrap_or_else(|error| panic!("{error}"));
                backend.put_fact(&fact).await.unwrap_or_else(|error| panic!("{error}"));
                let loaded = backend.get_fact(&id).await.unwrap_or_else(|error| panic!("{error}"));
                match loaded {
                    Some(loaded_fact) => {
                        assert_eq!(loaded_fact.id, fact.id);
                        assert_eq!(loaded_fact.subject, fact.subject);
                        assert_eq!(loaded_fact.predicate, fact.predicate);
                        assert_eq!(loaded_fact.object, fact.object);
                        assert_eq!(loaded_fact.metadata.version, fact.metadata.version);
                        assert_eq!(loaded_fact.metadata.source, fact.metadata.source);
                        assert_eq!(loaded_fact.metadata.content_hash, fact.metadata.content_hash);
                        assert_eq!(loaded_fact.metadata.projected_at_ms, fact.metadata.projected_at_ms);
                    }
                    None => panic!("fact must round-trip for subject {subject:?}"),
                }
            });
        }
    }
}
