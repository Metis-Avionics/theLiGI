//! Dual-store projection logic for theligi-knowledge.
use crate::{KnowledgeError, KnowledgeId, KnowledgeStore, ProjectedFact, Result};

/// Composed projection that fans-out writes and fans-in reads.
pub struct DualStoreProjection<O, H>
where
    O: KnowledgeStore,
    H: KnowledgeStore,
{
    pub oxigraph: O,
    pub helixdb: H,
}

impl<O, H> DualStoreProjection<O, H>
where
    O: KnowledgeStore,
    H: KnowledgeStore,
{
    pub fn new(oxigraph: O, helixdb: H) -> Self {
        Self { oxigraph, helixdb }
    }

    /// # Errors
    ///
    /// Returns an error if either authoritative projection cannot be written.
    pub async fn put_fact(&self, fact: &ProjectedFact) -> Result<()> {
        self.oxigraph.put_fact(fact).await?;
        if let Err(error) = self.helixdb.put_fact(fact).await {
            return Err(KnowledgeError::PartialProjection(error.to_string()));
        }
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error if both stores fail to read the requested fact.
    pub async fn get_fact(&self, id: &KnowledgeId) -> Result<Option<ProjectedFact>> {
        match self.oxigraph.get_fact(id).await {
            Ok(fact) => Ok(fact),
            Err(_) => self.helixdb.get_fact(id).await,
        }
    }
}
