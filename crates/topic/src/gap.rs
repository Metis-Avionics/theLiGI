//! Topic gap detection logic for theligi-topic.
use crate::{ContentArtifactRef, Topic, TopicGap, TopicResult};

pub async fn detect_gaps(
    topics: &[Topic],
    artifacts: &[ContentArtifactRef],
) -> TopicResult<Vec<TopicGap>> {
    let artifact_ids: std::collections::HashSet<_> = artifacts.iter().map(|a| a.id).collect();
    Ok(topics
        .iter()
        .filter(|topic| {
            topic.discovered_from.is_empty()
                || topic
                    .discovered_from
                    .iter()
                    .all(|artifact_id| !artifact_ids.contains(artifact_id))
        })
        .map(|topic| TopicGap {
            label: topic.label.clone(),
            score: topic.relevance_score,
            related_artifact_ids: topic.discovered_from.clone(),
        })
        .collect())
}
