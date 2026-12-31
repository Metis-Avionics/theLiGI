//! Telemetry normalization schema for theligi-telemetry.
//!
//! Canonical metric model with platform-specific normalization rules.

use serde::{Deserialize, Serialize};

/// Canonical engagement metric kinds.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum CanonicalMetric {
    Impressions,
    EngagementRate,
    Comments,
    Shares,
    Saves,
    Followers,
    ProfileViews,
    Clicks,
    Conversions,
}

/// Platform-agnostic normalized metric value.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NormalizedMetric {
    pub metric: CanonicalMetric,
    pub value: f64,
    pub platform: Platform,
    pub observed_at_ms: i64,
}

/// Source platform for a telemetry observation.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    LinkedIn,
    X,
    Instagram,
}

/// Platform-specific raw metric names that map to a canonical metric.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformMetricRule {
    pub platform: Platform,
    pub raw_name: String,
    pub canonical: CanonicalMetric,
}

/// Normalize a platform-specific raw metric name to its canonical form.
pub fn normalize_metric_name(platform: Platform, raw_name: &str) -> Option<CanonicalMetric> {
    let rules = platform_rules(platform);
    rules
        .iter()
        .find(|r| r.raw_name.eq_ignore_ascii_case(raw_name))
        .map(|r| r.canonical)
}

/// Get the platform-specific normalization rules.
pub fn platform_rules(platform: Platform) -> Vec<PlatformMetricRule> {
    // One authority: the shared completion of the canonical metric list.
    // The original table omitted the impressions/clicks/conversions rows
    // entirely, which `normalize_metric_name` surfaced as silent `None`s
    // (flagged in the store-swap review; fixed to match
    // `@specs/SPEC.toml [telemetry.normalization]`).
    match platform {
        Platform::LinkedIn => base_rules(
            platform,
            &[
                ("reactions", CanonicalMetric::EngagementRate),
                ("comments", CanonicalMetric::Comments),
                ("shares", CanonicalMetric::Shares),
                ("saves", CanonicalMetric::Saves),
                ("impressions", CanonicalMetric::Impressions),
                ("clicks", CanonicalMetric::Clicks),
                ("conversions", CanonicalMetric::Conversions),
                ("profile_views", CanonicalMetric::ProfileViews),
            ],
        ),
        Platform::X => base_rules(
            platform,
            &[
                ("likes", CanonicalMetric::EngagementRate),
                ("retweets", CanonicalMetric::Shares),
                ("replies", CanonicalMetric::Comments),
                ("bookmarks", CanonicalMetric::Saves),
                ("impressions", CanonicalMetric::Impressions),
                ("clicks", CanonicalMetric::Clicks),
                ("conversions", CanonicalMetric::Conversions),
                ("profile_views", CanonicalMetric::ProfileViews),
            ],
        ),
        Platform::Instagram => base_rules(
            platform,
            &[
                ("likes", CanonicalMetric::EngagementRate),
                ("comments", CanonicalMetric::Comments),
                ("shares", CanonicalMetric::Shares),
                ("saves", CanonicalMetric::Saves),
                ("impressions", CanonicalMetric::Impressions),
                ("clicks", CanonicalMetric::Clicks),
                ("conversions", CanonicalMetric::Conversions),
                ("profile_views", CanonicalMetric::ProfileViews),
            ],
        ),
    }
}

/// Build the rule table for one platform.
fn base_rules(platform: Platform, pairs: &[(&str, CanonicalMetric)]) -> Vec<PlatformMetricRule> {
    pairs
        .iter()
        .map(|(raw_name, canonical)| PlatformMetricRule {
            platform,
            raw_name: (*raw_name).into(),
            canonical: *canonical,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_unknown_metric() {
        assert_eq!(normalize_metric_name(Platform::X, "unknown_metric"), None);
    }

    // The `reactions`/`likes` → `EngagementRate` conflation is a known
    // upstream defect (flagged in the store-swap review): it stays in the
    // table for schema fidelity, and the feedback loop filters
    // `EngagementRate` out instead of silently recording it.

    #[test]
    fn normalize_linkedin_reactions() {
        assert_eq!(
            normalize_metric_name(Platform::LinkedIn, "reactions"),
            Some(CanonicalMetric::EngagementRate)
        );
    }

    #[test]
    fn normalize_x_likes() {
        assert_eq!(
            normalize_metric_name(Platform::X, "likes"),
            Some(CanonicalMetric::EngagementRate)
        );
    }

    #[test]
    fn normalize_platform_native_names() {
        assert_eq!(
            normalize_metric_name(Platform::LinkedIn, "comments"),
            Some(CanonicalMetric::Comments)
        );
        assert_eq!(
            normalize_metric_name(Platform::Instagram, "saves"),
            Some(CanonicalMetric::Saves)
        );
        assert_eq!(
            normalize_metric_name(Platform::X, "bookmarks"),
            Some(CanonicalMetric::Saves)
        );
    }

    // `engagements` never resolves to a canonical metric: the export
    // column is a raw count, and the conflation must not silently map it
    // to `EngagementRate`. It rides as a projection fact in the loop.
    #[test]
    fn normalize_engagements_is_not_silently_mapped() {
        assert_eq!(
            normalize_metric_name(Platform::LinkedIn, "engagements"),
            None
        );
        assert_eq!(normalize_metric_name(Platform::X, "engagements"), None);
        assert_eq!(
            normalize_metric_name(Platform::Instagram, "engagements"),
            None
        );
    }

    // Store-swap review gate: the impressions row was omitted entirely in
    // the original table and surfaced as silent `None`s — it must resolve
    // on every platform.
    #[test]
    fn normalize_impressions_on_all_platforms() {
        for platform in [Platform::LinkedIn, Platform::X, Platform::Instagram] {
            assert_eq!(
                normalize_metric_name(platform, "impressions"),
                Some(CanonicalMetric::Impressions),
                "impressions must normalize on {platform:?}"
            );
        }
    }
}
