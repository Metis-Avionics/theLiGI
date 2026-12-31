//! SPARQL executors for theligi-sparql.
//!
//! Two implementations of the crate's [`SparqlExecutor`] surface:
//!
//! * [`OxigraphSparqlExecutor`] — the real engine. It wraps an
//!   [Oxigraph](https://docs.rs/oxigraph) store (the semantic-graph
//!   authority named in `@specs/SPEC.toml`) and evaluates SPARQL 1.1
//!   SELECT and ASK queries with full algebra semantics: joins,
//!   FILTER, OPTIONAL, aggregates, property paths and named graphs.
//! * [`StubSparqlExecutor`] — the historical stub, kept only so the
//!   behavioural difference stays pinned by a test. It echoes the
//!   query text back as a single solution row and evaluates nothing.
//!   New code must use the Oxigraph executor.

use crate::{SparqlError, SparqlQuery, SparqlResult, SparqlResultType, SparqlSolution};
use oxigraph::io::RdfFormat;
use oxigraph::model::Term;
use oxigraph::sparql::{QueryResults, SparqlEvaluator};
use oxigraph::store::Store;
use std::sync::Arc;

// Re-export the crate-root trait under its historical module path so
// `theligi_sparql::executor::SparqlExecutor` keeps resolving.
pub use crate::SparqlExecutor;

/// Convert an Oxigraph term into the JSON value shape used by
/// [`SparqlSolution`]: IRIs and blank nodes become strings, typed
/// literals become JSON numbers/booleans where the datatype says so,
/// and every other literal becomes its lexical string value.
#[allow(unreachable_patterns)] // wildcard guards future/rdf-star term kinds
fn term_to_json(term: &Term) -> serde_json::Value {
    const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
    match term {
        Term::NamedNode(node) => serde_json::json!(node.as_str()),
        Term::BlankNode(node) => serde_json::json!(node.as_str()),
        Term::Literal(literal) => {
            let datatype = literal.datatype().as_str();
            let value = literal.value();
            if datatype == format!("{XSD}integer") {
                value
                    .parse::<i64>()
                    .map(|n| serde_json::json!(n))
                    .unwrap_or_else(|_| serde_json::json!(value))
            } else if datatype == format!("{XSD}decimal")
                || datatype == format!("{XSD}double")
                || datatype == format!("{XSD}float")
            {
                value
                    .parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                    .map(serde_json::Value::Number)
                    .unwrap_or_else(|| serde_json::json!(value))
            } else if datatype == format!("{XSD}boolean") {
                match value {
                    "true" | "1" => serde_json::json!(true),
                    "false" | "0" => serde_json::json!(false),
                    _ => serde_json::json!(value),
                }
            } else {
                serde_json::json!(value)
            }
        }
        // RDF-star triple terms (behind oxigraph's `rdf-star`
        // feature, not enabled here) and any future term kinds fall
        // back to their string representation.
        other => serde_json::json!(other.to_string()),
    }
}

/// Real SPARQL executor backed by an Oxigraph store.
///
/// SELECT queries return one [`SparqlSolution`] per solution, with
/// unbound variables simply absent from the row (that is how OPTIONAL
/// surfaces). ASK queries return exactly one solution binding the
/// variable `result` to a JSON boolean. Graph-returning queries
/// (CONSTRUCT/DESCRIBE) fail closed with [`SparqlError::Execution`]:
/// this API is a deterministic solution API, not a graph API.
pub struct OxigraphSparqlExecutor {
    store: Arc<Store>,
}

impl OxigraphSparqlExecutor {
    /// Create an executor over a fresh, empty in-memory store.
    pub fn try_new() -> SparqlResultType<Self> {
        Ok(Self {
            store: Arc::new(
                Store::new().map_err(|e| SparqlError::Execution(format!("store init: {e}")))?,
            ),
        })
    }

    /// Create an executor over an existing Oxigraph store (e.g. one
    /// opened from disk at composition time).
    pub fn from_store(store: Store) -> Self {
        Self {
            store: Arc::new(store),
        }
    }

    /// The underlying store, for composition-time loading and for
    /// callers that need quad-level access.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Load N-Triples data into the default graph.
    pub fn load_ntriples(&self, data: &str) -> SparqlResultType<()> {
        self.load(data, RdfFormat::NTriples)
    }

    /// Load Turtle data into the default graph.
    pub fn load_turtle(&self, data: &str) -> SparqlResultType<()> {
        self.load(data, RdfFormat::Turtle)
    }

    /// Load N-Quads data (default graph plus named graphs).
    pub fn load_nquads(&self, data: &str) -> SparqlResultType<()> {
        self.load(data, RdfFormat::NQuads)
    }

    fn load(&self, data: &str, format: RdfFormat) -> SparqlResultType<()> {
        self.store
            .load_from_slice(format, data.as_bytes())
            .map_err(|e| SparqlError::Parse(format!("rdf load: {e}")))
    }

    /// Whether the store currently holds no quads.
    pub fn is_empty(&self) -> SparqlResultType<bool> {
        Ok(self.len()? == 0)
    }

    /// Number of quads currently in the store.
    pub fn len(&self) -> SparqlResultType<usize> {
        self.store
            .len()
            .map_err(|e| SparqlError::Execution(format!("store len: {e}")))
    }

    /// Synchronous execution core. Oxigraph evaluation is blocking,
    /// so the async trait surface delegates here.
    pub fn execute_sync(&self, query: &SparqlQuery) -> SparqlResultType<SparqlResult> {
        let text = query.to_deterministic_string();
        let prepared = SparqlEvaluator::new()
            .parse_query(&text)
            .map_err(|e| SparqlError::Parse(e.to_string()))?;
        let results = prepared
            .on_store(&self.store)
            .execute()
            .map_err(|e| SparqlError::Execution(e.to_string()))?;
        match results {
            QueryResults::Solutions(solutions) => {
                let variables: Vec<String> = solutions
                    .variables()
                    .iter()
                    .map(|v| v.as_str().to_string())
                    .collect();
                let mut rows = Vec::new();
                for solution in solutions {
                    let solution =
                        solution.map_err(|e| SparqlError::Execution(e.to_string()))?;
                    let mut values = std::collections::HashMap::new();
                    for var in &variables {
                        if let Some(term) = solution.get(var.as_str()) {
                            values.insert(var.clone(), term_to_json(term));
                        }
                    }
                    rows.push(SparqlSolution { values });
                }
                Ok(SparqlResult { solutions: rows })
            }
            QueryResults::Boolean(value) => Ok(SparqlResult {
                solutions: vec![SparqlSolution {
                    values: {
                        let mut map = std::collections::HashMap::new();
                        map.insert("result".to_string(), serde_json::json!(value));
                        map
                    },
                }],
            }),
            QueryResults::Graph(_) => Err(SparqlError::Execution(
                "CONSTRUCT/DESCRIBE graph results are not supported by the deterministic solution API"
                    .to_string(),
            )),
        }
    }
}

impl Default for OxigraphSparqlExecutor {
    fn default() -> Self {
        Self::try_new().expect("in-memory Oxigraph store initialisation cannot fail")
    }
}

#[async_trait::async_trait]
impl crate::SparqlExecutor for OxigraphSparqlExecutor {
    async fn execute(&self, query: &SparqlQuery) -> SparqlResultType<SparqlResult> {
        self.execute_sync(query)
    }
}

/// Stub executor that echoes the query text as a single solution row.
///
/// Retained for compatibility and as the pinned counter-example in
/// the test suite: every semantic test in this module fails against
/// this implementation. Do not use it as an engine.
pub struct StubSparqlExecutor {
    _private: (),
}

impl StubSparqlExecutor {
    pub fn new() -> Self {
        Self { _private: () }
    }
}

impl Default for StubSparqlExecutor {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl crate::SparqlExecutor for StubSparqlExecutor {
    async fn execute(&self, query: &SparqlQuery) -> SparqlResultType<SparqlResult> {
        let solution = SparqlSolution {
            values: {
                let mut map = std::collections::HashMap::new();
                map.insert("query".to_string(), serde_json::json!(query.text));
                map
            },
        };
        Ok(SparqlResult {
            solutions: vec![solution],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    /// Minimal block-on so the async trait surface can be tested
    /// without pulling a runtime into this crate.
    fn block_on<F: Future>(future: F) -> F::Output {
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut future = std::pin::pin!(future);
        loop {
            match future.as_mut().poll(&mut cx) {
                Poll::Ready(value) => return value,
                Poll::Pending => std::thread::yield_now(),
            }
        }
    }

    const FIXTURE: &str = r#"
        @prefix : <http://ex.org/> .
        @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
        :alice :name "Alice" ; :age "30"^^xsd:integer ; :worksFor :acme ; :manager :carol .
        :bob   :name "Bob"   ; :age "25"^^xsd:integer ; :worksFor :acme .
        :carol :name "Carol" ; :age "41"^^xsd:integer .
        :acme  :name "Acme" ; :locatedIn :dublin .
        :dublin :name "Dublin" .
    "#;

    fn executor() -> OxigraphSparqlExecutor {
        let exec = OxigraphSparqlExecutor::try_new().expect("store");
        exec.load_turtle(FIXTURE).expect("fixture loads");
        exec
    }

    fn names(result: &SparqlResult, var: &str) -> Vec<String> {
        let mut out: Vec<String> = result
            .solutions
            .iter()
            .filter_map(|s| {
                s.values
                    .get(var)
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            })
            .collect();
        out.sort();
        out
    }

    /// A two-pattern join across a shared variable. The echo stub
    /// returns one row binding only `query`, so this fails against it.
    #[test]
    fn join_returns_only_rows_matching_both_patterns() {
        let exec = executor();
        let result = exec
            .execute_sync(&SparqlQuery::new(
                "PREFIX : <http://ex.org/> \
                 SELECT ?person ?orgName WHERE { \
                   ?p :worksFor ?org . ?org :name ?orgName . ?p :name ?person }",
            ))
            .expect("join executes");
        assert_eq!(result.len(), 2, "alice and bob work for acme");
        assert_eq!(names(&result, "person"), vec!["Alice", "Bob"]);
        assert_eq!(names(&result, "orgName"), vec!["Acme", "Acme"]);
        assert!(
            result
                .solutions
                .iter()
                .all(|s| !s.values.contains_key("query")),
            "real rows bind query variables, not the echo key"
        );
    }

    /// FILTER over a typed literal. The echo stub applies no filter
    /// and returns the query text, so this fails against it.
    #[test]
    fn filter_keeps_only_literals_above_threshold() {
        let exec = executor();
        let result = exec
            .execute_sync(&SparqlQuery::new(
                "PREFIX : <http://ex.org/> \
                 SELECT ?name ?age WHERE { ?p :name ?name ; :age ?age . FILTER(?age > 28) }",
            ))
            .expect("filter executes");
        assert_eq!(names(&result, "name"), vec!["Alice", "Carol"]);
        let ages: Vec<i64> = result
            .solutions
            .iter()
            .filter_map(|s| s.values.get("age").and_then(|v| v.as_i64()))
            .collect();
        assert!(
            ages.iter().all(|a| *a > 28),
            "ages are typed integers: {ages:?}"
        );
    }

    /// OPTIONAL: bound where the pattern exists, absent where it does
    /// not — the row survives either way. The echo stub has no notion
    /// of binding or absence, so this fails against it.
    #[test]
    fn optional_binds_when_present_and_leaves_unbound_when_absent() {
        let exec = executor();
        let result = exec
            .execute_sync(&SparqlQuery::new(
                "PREFIX : <http://ex.org/> \
                 SELECT ?name ?managerName WHERE { \
                   ?p :name ?name ; :worksFor :acme . \
                   OPTIONAL { ?p :manager ?m . ?m :name ?managerName } }",
            ))
            .expect("optional executes");
        assert_eq!(result.len(), 2, "both employees survive the OPTIONAL");
        let alice = result
            .solutions
            .iter()
            .find(|s| s.values.get("name").and_then(|v| v.as_str()) == Some("Alice"))
            .expect("alice row");
        assert_eq!(
            alice.values.get("managerName").and_then(|v| v.as_str()),
            Some("Carol")
        );
        let bob = result
            .solutions
            .iter()
            .find(|s| s.values.get("name").and_then(|v| v.as_str()) == Some("Bob"))
            .expect("bob row");
        assert!(
            !bob.values.contains_key("managerName"),
            "unbound OPTIONAL variable must be absent, not null"
        );
    }

    /// ASK must answer the question, both ways. The echo stub returns
    /// a solution row with no `result` binding, so this fails on it.
    #[test]
    fn ask_answers_true_and_false() {
        let exec = executor();
        let yes = exec
            .execute_sync(&SparqlQuery::new(
                "PREFIX : <http://ex.org/> ASK { :alice :worksFor :acme }",
            ))
            .expect("ask executes");
        assert_eq!(yes.len(), 1);
        assert_eq!(
            yes.solutions[0].values.get("result"),
            Some(&serde_json::json!(true))
        );
        let no = exec
            .execute_sync(&SparqlQuery::new(
                "PREFIX : <http://ex.org/> ASK { :carol :worksFor :acme }",
            ))
            .expect("ask executes");
        assert_eq!(
            no.solutions[0].values.get("result"),
            Some(&serde_json::json!(false))
        );
    }

    /// GROUP BY + COUNT aggregate over real data.
    #[test]
    fn group_by_count_aggregates_members_per_org() {
        let exec = executor();
        let result = exec
            .execute_sync(&SparqlQuery::new(
                "PREFIX : <http://ex.org/> \
                 SELECT ?org (COUNT(?p) AS ?n) WHERE { ?p :worksFor ?org } GROUP BY ?org",
            ))
            .expect("aggregate executes");
        assert_eq!(result.len(), 1);
        assert_eq!(
            result.solutions[0].values.get("n"),
            Some(&serde_json::json!(2)),
            "two people work for acme"
        );
    }

    /// Property-path reachability (transitive closure), the SPOF
    /// differential's core operation.
    #[test]
    fn property_path_follows_transitive_edges() {
        let exec = executor();
        let result = exec
            .execute_sync(&SparqlQuery::new(
                "PREFIX : <http://ex.org/> \
                 SELECT ?to WHERE { :alice (:manager|:worksFor|:locatedIn)+ ?to }",
            ))
            .expect("path executes");
        // alice -manager-> carol; alice -worksFor-> acme -locatedIn-> dublin.
        assert_eq!(
            names(&result, "to"),
            vec![
                "http://ex.org/acme",
                "http://ex.org/carol",
                "http://ex.org/dublin"
            ]
        );
    }

    /// Malformed SPARQL is a typed parse error, never an echoed Ok.
    /// The echo stub returns Ok for any text, so this fails on it.
    #[test]
    fn invalid_sparql_is_a_typed_parse_error() {
        let exec = executor();
        let err = exec
            .execute_sync(&SparqlQuery::new("SELECT WHERE { this is not sparql"))
            .expect_err("malformed query must error");
        assert!(
            matches!(err, SparqlError::Parse(_)),
            "expected Parse error, got {err:?}"
        );
    }

    /// Empty-result semantics: a valid query with no matches returns
    /// zero solutions — not one echo row.
    #[test]
    fn no_match_returns_zero_solutions_not_an_echo() {
        let exec = executor();
        let result = exec
            .execute_sync(&SparqlQuery::new(
                "PREFIX : <http://ex.org/> SELECT ?p WHERE { ?p :worksFor :globex }",
            ))
            .expect("query executes");
        assert!(result.is_empty());
    }

    /// The async trait surface (the public API callers use) executes
    /// the same engine.
    #[test]
    fn async_trait_surface_executes_real_queries() {
        let exec = executor();
        let result = block_on(exec.execute(&SparqlQuery::new(
            "PREFIX : <http://ex.org/> SELECT ?name WHERE { :acme :name ?name }",
        )))
        .expect("trait execute");
        assert_eq!(names(&result, "name"), vec!["Acme"]);
    }

    /// LIMIT/OFFSET injected by SparqlQuery page a deterministically
    /// ordered result set.
    #[test]
    fn limit_offset_page_an_ordered_result() {
        let exec = executor();
        let query = SparqlQuery::new(
            "PREFIX : <http://ex.org/> \
             SELECT ?name WHERE { ?p :name ?name ; :age ?age } ORDER BY ASC(?name)",
        )
        .with_limit(1)
        .with_offset(1);
        let result = exec.execute_sync(&query).expect("paging executes");
        assert_eq!(
            names(&result, "name"),
            vec!["Bob"],
            "second row of Alice,Bob,Carol"
        );
    }

    /// Mechanical discrimination proof: the semantic bar used by the
    /// tests above (real bindings, typed errors, ASK results) is one
    /// the echo stub measurably fails — it is not asserted, it is run.
    #[test]
    fn stub_measurably_fails_the_semantic_bar() {
        let stub = StubSparqlExecutor::new();
        // Join bar: 2 rows binding `person`. Stub: 1 echo row, no binding.
        let joined = block_on(stub.execute(&SparqlQuery::new(
            "PREFIX : <http://ex.org/> \
             SELECT ?person ?orgName WHERE { \
               ?p :worksFor ?org . ?org :name ?orgName . ?p :name ?person }",
        )))
        .expect("stub never errors");
        assert_ne!(joined.len(), 2);
        assert!(
            joined
                .solutions
                .iter()
                .all(|s| !s.values.contains_key("person"))
        );
        // Parse bar: malformed SPARQL must be Err(Parse). Stub: Ok.
        let parsed = block_on(stub.execute(&SparqlQuery::new("SELECT WHERE { nope")));
        assert!(parsed.is_ok(), "stub echoes even malformed queries");
        // ASK bar: a solution binding `result`. Stub: no such binding.
        let asked = block_on(stub.execute(&SparqlQuery::new(
            "PREFIX : <http://ex.org/> ASK { :alice :worksFor :acme }",
        )))
        .expect("stub never errors");
        assert!(!asked.solutions[0].values.contains_key("result"));
    }

    /// Counter-example pinned: the stub still echoes and evaluates
    /// nothing. If this ever starts passing the semantic tests above,
    /// the stub has silently become an engine and this test is wrong.
    #[test]
    fn stub_still_echoes_and_evaluates_nothing() {
        let stub = StubSparqlExecutor::new();
        let result = block_on(stub.execute(&SparqlQuery::new(
            "PREFIX : <http://ex.org/> SELECT ?name WHERE { :acme :name ?name }",
        )))
        .expect("stub never errors");
        assert_eq!(result.len(), 1);
        assert!(result.solutions[0].values.contains_key("query"));
        assert!(!result.solutions[0].values.contains_key("name"));
    }
}
