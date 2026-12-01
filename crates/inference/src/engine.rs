//! Fail-closed inference engine for theligi-inference.
use crate::{
    AffinityScores, InferenceEngine, InferenceInput, InferenceResult, LinkPrediction,
    NodeEmbedding, PerformancePrediction, TopicRanking,
};

pub struct InferenceEngineImpl {
    _private: (),
}

impl Default for InferenceEngineImpl {
    fn default() -> Self {
        Self::new()
    }
}

impl InferenceEngineImpl {
    #[must_use]
    pub fn new() -> Self {
        Self { _private: () }
    }
}

#[async_trait::async_trait]
impl InferenceEngine for InferenceEngineImpl {
    async fn node_embedding(&self, _input: &InferenceInput) -> InferenceResult<Vec<NodeEmbedding>> {
        Err(crate::InferenceError::ModelNotLoaded)
    }

    async fn link_prediction(
        &self,
        _input: &InferenceInput,
    ) -> InferenceResult<Vec<LinkPrediction>> {
        Err(crate::InferenceError::ModelNotLoaded)
    }

    async fn topic_ranking(&self, _input: &InferenceInput) -> InferenceResult<Vec<TopicRanking>> {
        Err(crate::InferenceError::ModelNotLoaded)
    }

    async fn audience_affinity(
        &self,
        _input: &InferenceInput,
    ) -> InferenceResult<Vec<AffinityScores>> {
        Err(crate::InferenceError::ModelNotLoaded)
    }

    async fn platform_affinity(
        &self,
        _input: &InferenceInput,
    ) -> InferenceResult<Vec<AffinityScores>> {
        Err(crate::InferenceError::ModelNotLoaded)
    }

    async fn content_affinity(
        &self,
        _input: &InferenceInput,
    ) -> InferenceResult<Vec<AffinityScores>> {
        Err(crate::InferenceError::ModelNotLoaded)
    }

    async fn performance_prediction(
        &self,
        _input: &InferenceInput,
    ) -> InferenceResult<Vec<PerformancePrediction>> {
        Err(crate::InferenceError::ModelNotLoaded)
    }
}
