//! Legacy `Oxigraph` boundary. The concrete `Oxigraph` client is supplied at composition time.
//!
//! Superseded by [`crate::oxigraph_real::SemanticGraphBackend`] — the real
//! RDF/SPARQL authority with the theSix ladder. This type remains exported for
//! existing composition sites until they move over; it is the in-memory `DashMap`
//! stand-in only (`StoreRole::SemanticGraph`, fail-closed `query`).
use crate::{KnowledgeError, KnowledgeId, KnowledgeStore, ProjectedFact, Result, StoreRole};
use dashmap::DashMap;
use std::sync::Arc;

pub struct OxigraphBackend {
    facts: Arc<DashMap<KnowledgeId, ProjectedFact>>,
}

impl OxigraphBackend {
    #[must_use]
    pub fn new() -> Self {
        Self {
            facts: Arc::new(DashMap::new()),
        }
    }
}

impl Default for OxigraphBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl KnowledgeStore for OxigraphBackend {
    fn role(&self) -> StoreRole {
        StoreRole::SemanticGraph
    }

    async fn put_fact(&self, fact: &ProjectedFact) -> Result<()> {
        fact.validate()?;
        self.facts.insert(fact.id, fact.clone());
        Ok(())
    }

    async fn get_fact(&self, id: &KnowledgeId) -> Result<Option<ProjectedFact>> {
        Ok(self.facts.get(id).map(|fact| fact.clone()))
    }

    async fn query(&self, query: &str) -> Result<Vec<ProjectedFact>> {
        if query.trim().is_empty() {
            return Err(KnowledgeError::Backend("empty SPARQL query".to_string()));
        }
        Err(KnowledgeError::QueryUnsupported(StoreRole::SemanticGraph))
    }
}
