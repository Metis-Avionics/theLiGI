//! The real SPARQL executor over the semantic graph authority.
//!
//! [`OxigraphSparqlExecutor`] binds the public [`SparqlExecutor`] contract
//! (crate root) to the theSix-backed RDF authority
//! (`theligi_knowledge::oxigraph_real::SemanticGraphBackend`): the
//! deterministic query string from [`SparqlQuery::to_deterministic_string`] is
//! executed through the backend's cached `select_solutions` path, and each
//! solution row becomes a [`SparqlSolution`].
//!
//! Note: `crates/sparql/src/executor.rs` declares a second trait named
//! `SparqlExecutor`; this module implements the crate-root one (which is also
//! the intended public export), leaving the internal duplicate untouched.

use std::sync::Arc;

use theligi_knowledge::oxigraph_real::SemanticGraphBackend;

use crate::{
    SparqlError, SparqlExecutor, SparqlQuery, SparqlResult, SparqlResultType, SparqlSolution,
};

/// Deterministic SPARQL execution against the RDF/SPARQL authority.
#[derive(Clone)]
pub struct OxigraphSparqlExecutor {
    backend: Arc<SemanticGraphBackend>,
}

impl OxigraphSparqlExecutor {
    /// Bind a backend.
    #[must_use]
    pub fn new(backend: Arc<SemanticGraphBackend>) -> Self {
        Self { backend }
    }

    /// The bound backend.
    #[must_use]
    pub fn backend(&self) -> &Arc<SemanticGraphBackend> {
        &self.backend
    }
}

#[async_trait::async_trait]
impl SparqlExecutor for OxigraphSparqlExecutor {
    /// Execute a deterministic query; fails closed on empty query text, and
    /// maps backend errors to the typed [`SparqlError`] variants.
    async fn execute(&self, query: &SparqlQuery) -> SparqlResultType<SparqlResult> {
        if query.text.trim().is_empty() {
            return Err(SparqlError::Parse("query text is empty".to_string()));
        }
        let deterministic = query.to_deterministic_string();
        let rows = self
            .backend
            .select_solutions(&deterministic)
            .await
            .map_err(|error| SparqlError::Execution(error.to_string()))?;
        Ok(SparqlResult {
            solutions: rows
                .into_iter()
                .map(|row| SparqlSolution { values: row })
                .collect(),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::SparqlOrderTerm;
    use theligi_knowledge::{KnowledgeStore, ProjectedFact, ProjectionMetadata};
    use uuid::Uuid;

    async fn backend_with_engagements() -> Arc<SemanticGraphBackend> {
        let backend =
            Arc::new(SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}")));
        for (subject, count) in [("post/a", "1200"), ("post/b", "800"), ("post/c", "5000")] {
            let fact = ProjectedFact {
                id: Uuid::new_v4(),
                subject: subject.to_string(),
                predicate: "engagements".to_string(),
                object: count.to_string(),
                metadata: ProjectionMetadata {
                    version: "test".to_string(),
                    source: "sparql-executor-test".to_string(),
                    content_hash: "test".to_string(),
                    projected_at_ms: 1,
                },
            };
            backend
                .put_fact(&fact)
                .await
                .unwrap_or_else(|error| panic!("{error}"));
        }
        backend
    }

    #[tokio::test]
    async fn deterministic_order_and_limit_over_the_authority() {
        let executor = OxigraphSparqlExecutor::new(backend_with_engagements().await);
        let query = SparqlQuery::new(
            "SELECT ?subject ?term WHERE { ?subject <tag:theligi:p/engagements> ?term }",
        )
        .with_order_by(vec![SparqlOrderTerm::DescTerm])
        .with_limit(2);
        assert_eq!(
            query.to_deterministic_string(),
            "SELECT ?subject ?term WHERE { ?subject <tag:theligi:p/engagements> ?term } ORDER BY DESC(?term) LIMIT 2"
        );
        let result = executor
            .execute(&query)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(result.len(), 2);
        let terms: Vec<String> = result
            .solutions
            .iter()
            .map(|solution| {
                solution
                    .values
                    .get("term")
                    .and_then(|value| match value {
                        serde_json::Value::String(text) => Some(text.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("?term must be bound"))
            })
            .collect();
        assert_eq!(terms, ["5000", "1200"]);
    }

    #[tokio::test]
    async fn empty_query_text_fails_closed() {
        let executor = OxigraphSparqlExecutor::new(backend_with_engagements().await);
        let outcome = executor.execute(&SparqlQuery::new("   ")).await;
        assert!(matches!(outcome, Err(SparqlError::Parse(_))));
    }

    #[tokio::test]
    async fn broken_query_maps_to_the_typed_execution_error() {
        let executor = OxigraphSparqlExecutor::new(Arc::new(
            SemanticGraphBackend::new().unwrap_or_else(|error| panic!("{error}")),
        ));
        let outcome = executor
            .execute(&SparqlQuery::new("SELEC ?x WHERE {"))
            .await;
        assert!(matches!(outcome, Err(SparqlError::Execution(_))));
    }

    #[tokio::test]
    async fn rows_carry_the_fact_shape_the_backend_decoded() {
        let executor = OxigraphSparqlExecutor::new(backend_with_engagements().await);
        let query = SparqlQuery::new(
            "SELECT ?s ?fact WHERE { ?s <tag:theligi:p/engagements> ?term . ?fact <tag:theligi:p/object> ?o_text . FILTER(STR(?term) = STR(?o_text)) }",
        );
        let result = executor
            .execute(&query)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(result.len(), 3);
        for solution in &result.solutions {
            let subject = solution.values.get("s").unwrap_or_else(|| panic!("?s"));
            assert!(subject.is_string(), "?s must be a term string");
            let fact = solution
                .values
                .get("fact")
                .unwrap_or_else(|| panic!("?fact"));
            assert!(
                fact.as_str()
                    .is_some_and(|iri| iri.starts_with("tag:theligi:facts/")),
                "?fact must be a fact-node IRI, got {fact}"
            );
        }
    }
}
