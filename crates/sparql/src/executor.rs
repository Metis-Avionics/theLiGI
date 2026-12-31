//! Deterministic SPARQL executor module for theligi-sparql.
//!
//! One authority per concept: the `SparqlExecutor` contract lives at the
//! crate root; this module re-exports it rather than redefining a second,
//! shape-identical trait (the historical shadow two definitions created —
//! see the `use theligi_sparql::*` ambiguity flag from the store-swap review).
pub use crate::SparqlExecutor;

use crate::{SparqlQuery, SparqlResult, SparqlResultType, SparqlSolution};

/// Stub executor that echoes the query text as a single solution row.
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
impl SparqlExecutor for StubSparqlExecutor {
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
