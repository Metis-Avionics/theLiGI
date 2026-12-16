//! `HelixDB` boundary. The concrete `HelixDB` client is supplied at composition time.
//!
//! Operational graph authority; `HelixDB` runtime integration is pending (the
//! helix CLI integration is a separate workstream). Until then this type remains
//! the `DashMap` stand-in behind `DualStoreProjection`: same `KnowledgeStore`
//! surface, no operational graph semantics, no vector intelligence.
use crate::{KnowledgeError, KnowledgeId, KnowledgeStore, ProjectedFact, Result, StoreRole};
use dashmap::DashMap;
use std::sync::Arc;

pub struct HelixDbBackend {
    facts: Arc<DashMap<KnowledgeId, ProjectedFact>>,
}

impl HelixDbBackend {
    #[must_use]
    pub fn new() -> Self {
        Self {
            facts: Arc::new(DashMap::new()),
        }
    }
}

impl Default for HelixDbBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl KnowledgeStore for HelixDbBackend {
    fn role(&self) -> StoreRole {
        StoreRole::OperationalGraph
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
            return Err(KnowledgeError::Backend("empty query".to_string()));
        }
        Err(KnowledgeError::QueryUnsupported(
            StoreRole::OperationalGraph,
        ))
    }
}
