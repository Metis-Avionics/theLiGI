//! # theligi-tabular
//!
//! Tabular ingestion of LinkedIn analytics CSV/XLSX exports into typed
//! messages with full acquisition provenance. Deterministic, fail-closed,
//! no direct store mutation.
//!
//! ## Inheritance
//!
//! - Provenance contract from `@specs/SUBSYSTEM.toml` `[acquisition.provenance]`
//!   and `[tabular.provenance]` (blake3 content hash, parser version, and
//!   extraction rule version)
//! - Message conventions from `theligi-message` / `themql-message`
//!
//! ## Ingestion budgets
//!
//! Whole-file and whole-workbook materialization is bounded fail-closed: a
//! hostile 10M-cell sheet or a calamine-driven zip expansion must surface as
//! a typed refusal instead of exhausting memory. [`load_dir`] pre-flights
//! every file against [`MAX_FILE_BYTES`] bytes before reading it, and the
//! parsers count materialized cells and rows while they materialize, refusing
//! an export past [`MAX_CELL_COUNT`] cells or [`MAX_ROWS_PER_SHEET`] rows
//! (per sheet; a CSV export counts as one sheet). The limits are overridable
//! for tests and small-scale ingestion via [`Limits`].
//!
//! See `@specs/SPEC.toml` `[tabular]` and `@specs/SUBSYSTEM.toml` `[tabular]`.

#![warn(missing_docs)]
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

use serde::{Deserialize, Serialize};

pub mod linkedin;

pub use linkedin::{
    DailyPoint, DemographicRow, DemographicsReport, DiscoverySummary, EngagementSeries,
    FollowerPoint, FollowersSeries, LinkedInReport, MostRecentPosts, PostPerformance, ReportKind,
    TopPostsReport, parse_csv_report, parse_csv_report_with_limits, parse_file_bytes, parse_xlsx,
    parse_xlsx_with_limits,
};
pub use theligi_core::SchemaVersion;
pub use theligi_message::{CausationId, CorrelationId, MessageEnvelope};

/// Version identifier of the LinkedIn Aggregate Analytics extraction rules.
pub const EXTRACTION_RULE_VERSION: &str = "linkedin-aggregate-analytics-v1";

/// Maximum accepted export size, in bytes (64 MiB).
///
/// [`load_dir`] pre-flights this against a file's metadata *before* reading
/// it and re-checks the read bytes afterwards, so a runaway export fails
/// closed as [`TabularError::FileTooLarge`] instead of materializing itself
/// into memory. The byte cap bounds the read only; [`MAX_CELL_COUNT`] and
/// [`MAX_ROWS_PER_SHEET`] bound the materialized parse.
pub const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;

/// Maximum total materialized cells per export (1,000,000).
///
/// The cap counts materialized cells — CSV fields, or the dense cells of
/// every workbook sheet combined — not the byte length of a single field. A
/// large cell *value* stays acceptable on purpose: provenance and the typed
/// report must carry the value verbatim, so bounding cell length would
/// corrupt the provenance contract instead of protecting memory; the total
/// cell count is what scales the parse buffer.
pub const MAX_CELL_COUNT: usize = 1_000_000;

/// Maximum materialized rows per sheet (200,000). A CSV export counts as one
/// sheet.
pub const MAX_ROWS_PER_SHEET: usize = 200_000;

/// Ingestion budget overrides for tests and small-scale ingestion.
///
/// Every parser accepts a [`Limits`] and fails closed against it;
/// [`load_dir`] pre-flights [`MAX_FILE_BYTES`]. Without an explicit override
/// the documented workspace budget applies ([`Limits::global`]). A budget of
/// zero refuses every non-empty export — budgets are inclusive maxima, never
/// stretched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Per-file size cap in bytes (defaults to [`MAX_FILE_BYTES`]).
    pub file_bytes: usize,
    /// Per-export materialized-cell cap (defaults to [`MAX_CELL_COUNT`]).
    pub cells_per_export: usize,
    /// Per-sheet materialized-row cap (defaults to [`MAX_ROWS_PER_SHEET`]).
    pub rows_per_sheet: usize,
}

impl Limits {
    /// The documented workspace budget: [`MAX_FILE_BYTES`],
    /// [`MAX_CELL_COUNT`], and [`MAX_ROWS_PER_SHEET`].
    #[must_use]
    pub const fn global() -> Self {
        Self {
            file_bytes: MAX_FILE_BYTES,
            cells_per_export: MAX_CELL_COUNT,
            rows_per_sheet: MAX_ROWS_PER_SHEET,
        }
    }
}

impl Default for Limits {
    /// The documented workspace budget ([`Limits::global`]).
    fn default() -> Self {
        Self::global()
    }
}

/// Typed failures for tabular ingestion. All variants fail closed: a failed
/// parse never yields partial or fabricated output.
#[derive(Debug, thiserror::Error)]
pub enum TabularError {
    /// A row violated the documented export layout.
    #[error("malformed row in {report}: {reason}")]
    MalformedRow {
        /// Canonical report label (`discovery`, `engagement`, …).
        report: String,
        /// What was wrong, including the 1-based row number where known.
        reason: String,
    },
    /// A required header, anchor line, or key was absent (this includes
    /// empty input).
    #[error("missing header in {report}: {header}")]
    MissingHeader {
        /// Canonical report label.
        report: String,
        /// Description of the missing header or anchor.
        header: String,
    },
    /// A sheet name or file-name report token is not a supported report.
    #[error("unsupported report: {0}")]
    UnsupportedReport(String),
    /// The file name does not carry a `.csv` or `.xlsx` extension.
    #[error("unknown file extension: {0}")]
    UnknownExtension(String),
    /// A file exceeded the ingest byte cap ([`MAX_FILE_BYTES`]) and was
    /// refused before its bytes were read into memory.
    #[error("file too large: {path} is {size} bytes, limit {MAX_FILE_BYTES}")]
    FileTooLarge {
        /// The refused file as presented to ingestion (name inside
        /// [`load_dir`]'s directory).
        path: String,
        /// The file's actual size in bytes at refusal.
        size: u64,
    },
    /// Materializing an export would exceed the ingestion budget:
    /// [`MAX_CELL_COUNT`] cells across the export or [`MAX_ROWS_PER_SHEET`]
    /// rows in a sheet. The export is refused whole — never partially parsed.
    #[error(
        "cell/row budget exceeded in {path_or_sheet}: {count} materialized \
         cells/rows exceed the documented budget (MAX_CELL_COUNT / \
         MAX_ROWS_PER_SHEET)"
    )]
    CellBudgetExceeded {
        /// Identity of the refusing sheet: the sheet name for workbook
        /// sheets, the export file name for file-routed CSV exports, or the
        /// report label for report-routed CSV parsing (a CSV has no file
        /// name there).
        path_or_sheet: String,
        /// The count at refusal: the exceeded cell budget (cells) or the
        /// exceeded per-sheet row budget (rows), whichever fired.
        count: usize,
    },
    /// The workbook could not be opened or read.
    #[error("workbook error: {0}")]
    Workbook(String),
    /// The CSV payload could not be decoded as UTF-8.
    #[error("invalid input encoding: {0}")]
    InvalidEncoding(String),
    /// Filesystem access failed.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON serialization failed during a message round-trip.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

/// Acquisition provenance for an ingested tabular export.
///
/// Inherits the `@specs/SUBSYSTEM.toml` `[acquisition.provenance]` contract:
/// source identity, retrieval instant, blake3 content hash, acquisition
/// method, parser version, and extraction rule version.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TabularProvenance {
    /// Identity of the export source. For local file ingestion this records
    /// the export file's name, the only identity available offline.
    pub source_url: Option<String>,
    /// Wall-clock instant of ingestion, in epoch milliseconds.
    pub retrieved_at_ms: i64,
    /// blake3 hex digest of the ingested file bytes.
    pub content_hash: String,
    /// How the bytes were acquired.
    pub acquisition_method: String,
    /// Version of this parser crate (`CARGO_PKG_VERSION`).
    pub parser_version: String,
    /// Version of the extraction rules applied
    /// ([`EXTRACTION_RULE_VERSION`]).
    pub extraction_rule_version: String,
}

impl TabularProvenance {
    /// Build provenance for a local export: hashes `content_bytes` with
    /// blake3 and records the file `name` as the source identity, tagged
    /// `local_file_export`.
    pub fn for_file(name: &str, content_bytes: &[u8]) -> Self {
        Self {
            source_url: Some(name.to_string()),
            retrieved_at_ms: chrono::Utc::now().timestamp_millis(),
            content_hash: blake3::hash(content_bytes).to_hex().to_string(),
            acquisition_method: "local_file_export".to_string(),
            parser_version: env!("CARGO_PKG_VERSION").to_string(),
            extraction_rule_version: EXTRACTION_RULE_VERSION.to_string(),
        }
    }
}

/// Typed payload emitted for each parsed tabular report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabularIngestMessage {
    /// The parsed report.
    pub report: LinkedInReport,
    /// Full acquisition provenance for the exporting file.
    pub provenance: TabularProvenance,
}

/// Wrap a parsed `report` with `provenance` in a fresh message envelope.
///
/// The envelope carries `SchemaVersion("1")` plus fresh correlation and
/// causation ids. Parsing itself is deterministic; the ids and the provenance
/// retrieval instant are the only non-deterministic fields by design.
pub fn into_envelope(
    report: LinkedInReport,
    provenance: &TabularProvenance,
) -> MessageEnvelope<TabularIngestMessage> {
    MessageEnvelope::new(
        CorrelationId::new(),
        CausationId::new(),
        SchemaVersion::new("1"),
        TabularIngestMessage {
            report,
            provenance: provenance.clone(),
        },
    )
}

/// Ingest every `*.csv` and `*.xlsx` export in `dir` (single level).
///
/// Files are processed in byte-sorted file-name order and each parsed report
/// becomes its own envelope, so an unchanged directory yields unchanged
/// reports in a stable order. Every malformed export fails closed.
///
/// # Budgets and skips
///
/// * A file whose size exceeds [`MAX_FILE_BYTES`] is refused before its
///   bytes are read — [`TabularError::FileTooLarge`] fails the whole batch,
///   never a partial ingest. The read bytes are re-checked after the `read`
///   in case the file grew between the metadata pre-flight and the read.
/// * A file whose name cannot be represented as UTF-8 is skipped *loudly*: a
///   `tracing::warn!` records the lossy file name and the skip reason, the
///   batch continues without it, and no envelope is produced for it. This
///   keeps the `Vec` contract of [`load_dir`] stable while making the
///   break observable (purple-team finding M7, item 4).
/// * Non-tabular entries (other extensions, directories) are skipped
///   silently by design: they are not ingestion candidates.
///
/// # Errors
///
/// Propagates [`TabularError`] from directory listing, file reads (including
/// the [`TabularError::FileTooLarge`] pre-flight), and
/// [`parse_file_bytes`](linkedin::parse_file_bytes).
pub fn load_dir(dir: &Path) -> Result<Vec<MessageEnvelope<TabularIngestMessage>>, TabularError> {
    let mut names: Vec<(String, u64)> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            tracing::warn!(
                file = %file_name.to_string_lossy(),
                reason = "non-utf8 file name cannot be routed to a report",
                "skipping tabular export candidate",
            );
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".csv") || lower.ends_with(".xlsx") {
            names.push((name.to_string(), entry.metadata()?.len()));
        }
    }
    names.sort();

    let mut messages = Vec::new();
    for (name, size) in &names {
        if *size > MAX_FILE_BYTES as u64 {
            return Err(TabularError::FileTooLarge {
                path: name.clone(),
                size: *size,
            });
        }
        let bytes = std::fs::read(dir.join(name))?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(TabularError::FileTooLarge {
                path: name.clone(),
                size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            });
        }
        let reports = linkedin::parse_file_bytes(name, &bytes)?;
        let provenance = TabularProvenance::for_file(name, &bytes);
        tracing::debug!(file = %name, reports = reports.len(), "ingested tabular export");
        for report in reports {
            messages.push(into_envelope(report, &provenance));
        }
    }
    Ok(messages)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use uuid::Uuid;

    const ENGAGEMENT_CSV: &str =
        "Date,Impressions,Engagements\n8/29/2025,1204,34\n8/30/2025,986,21\n";
    const DISCOVERY_CSV: &str =
        "Overall Performance,8/29/2025 - 8/28/2026\nImpressions,69371\nMembers reached,30164\n";

    use std::path::PathBuf;

    /// Temporary directory removed on drop (hermetic, no fixture files).
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("theligi-tabular-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    /// Hand-rolled `tracing::Subscriber` that captures WARN event fields, so
    /// the non-UTF-8-name skip warning can be asserted hermetically (no
    /// subscriber dependency in tests).
    struct WarnCapture(
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        std::sync::atomic::AtomicU64,
    );

    impl WarnCapture {
        /// The subscriber and the collected warning-field strings.
        fn new() -> (Self, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
            let warnings = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let subscriber = Self(warnings.clone(), std::sync::atomic::AtomicU64::new(1));
            (subscriber, warnings)
        }
    }

    impl tracing::Subscriber for WarnCapture {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _attrs: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            let next = self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tracing::span::Id::from_u64(next.max(1))
        }

        fn record(&self, _id: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _id: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            if *event.metadata().level() == tracing::Level::WARN {
                let mut collector = FieldCollector(Vec::new());
                event.record(&mut collector);
                self.0.lock().unwrap().extend(collector.0);
            }
        }

        fn enter(&self, _id: &tracing::span::Id) {}
        fn exit(&self, _id: &tracing::span::Id) {}
    }

    /// Collects a WARN event's fields as `name=value` strings.
    struct FieldCollector(Vec<String>);

    impl tracing::field::Visit for FieldCollector {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push(format!("{field}={value:?}"));
        }

        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.push(format!("{field}={value}"));
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn provenance_for_file_is_complete_and_deterministic() {
        let first = TabularProvenance::for_file("engagement-ENGAGEMENT.csv", b"Date,Impressions\n");
        let second =
            TabularProvenance::for_file("engagement-ENGAGEMENT.csv", b"Date,Impressions\n");
        let different = TabularProvenance::for_file("engagement-ENGAGEMENT.csv", b"Date,Views\n");

        assert_eq!(
            first.source_url.as_deref(),
            Some("engagement-ENGAGEMENT.csv")
        );
        assert!(first.retrieved_at_ms > 0);
        assert_eq!(first.content_hash, second.content_hash);
        assert_ne!(first.content_hash, different.content_hash);
        assert_eq!(first.content_hash.len(), 64);
        assert!(
            first
                .content_hash
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        );
        assert_eq!(first.acquisition_method, "local_file_export");
        assert_eq!(first.parser_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(
            first.extraction_rule_version,
            "linkedin-aggregate-analytics-v1"
        );
    }

    #[test]
    fn envelope_carries_schema_v1_complete_provenance_and_round_trips() {
        let provenance =
            TabularProvenance::for_file("daily-ENGAGEMENT.csv", ENGAGEMENT_CSV.as_bytes());
        let report = parse_csv_report(ReportKind::Engagement, ENGAGEMENT_CSV).unwrap();
        let envelope = into_envelope(report.clone(), &provenance);

        assert_eq!(envelope.schema_version.as_str(), "1");
        assert!(!envelope.correlation_id.0.is_nil());
        assert!(!envelope.causation_id.0.is_nil());

        let payload = &envelope.payload;
        assert_eq!(payload.report, report);
        let values = [
            payload.provenance.source_url.as_deref().unwrap_or_default(),
            payload.provenance.content_hash.as_str(),
            payload.provenance.acquisition_method.as_str(),
            payload.provenance.parser_version.as_str(),
            payload.provenance.extraction_rule_version.as_str(),
        ];
        assert!(
            values.iter().all(|value| !value.is_empty()),
            "provenance incomplete: {payload:?}"
        );
        assert_ne!(payload.provenance.retrieved_at_ms, 0);

        let report_json = serde_json::to_string(&payload.report).unwrap();
        let round_tripped: LinkedInReport = serde_json::from_str(&report_json).unwrap();
        assert_eq!(round_tripped, report);

        let envelope_json = serde_json::to_string(&envelope).unwrap();
        let envelope_back: MessageEnvelope<TabularIngestMessage> =
            serde_json::from_str(&envelope_json).unwrap();
        assert_eq!(envelope_back.payload, envelope.payload);
        assert_eq!(
            envelope_back.correlation_id, envelope.correlation_id,
            "correlation id survives the serde round trip"
        );
    }

    #[test]
    fn serde_json_round_trips_every_report_variant() {
        let top_posts_csv = "Maximum of 50 posts per group.\n\nPost URL,Post Publish Date,Engagements,,,Post URL,Post Publish Date,Impressions\nhttps://www.linkedin.com/posts/raliane_systemsthinking-share-42-aQlO,8/29/2025,3,,,https://www.linkedin.com/posts/raliane_systemsthinking-share-42-aQlO,8/29/2025,41\n";
        let samples: [(LinkedInReport, &str); 7] = [
            (
                parse_csv_report(ReportKind::Discovery, DISCOVERY_CSV).unwrap(),
                "discovery",
            ),
            (
                parse_csv_report(ReportKind::Engagement, ENGAGEMENT_CSV).unwrap(),
                "engagement",
            ),
            (
                parse_csv_report(ReportKind::TopPosts, top_posts_csv).unwrap(),
                "top_posts",
            ),
            (
                LinkedInReport::MostRecentPosts(MostRecentPosts {
                    by_engagements: Vec::new(),
                    by_impressions: Vec::new(),
                }),
                "most_recent_posts",
            ),
            (
                parse_csv_report(
                    ReportKind::Followers,
                    "Total followers on 8/29/2025,1876\n\nDate,New followers\n8/29/2025,7\n",
                )
                .unwrap(),
                "followers",
            ),
            (
                parse_csv_report(
                    ReportKind::AudienceDemographics,
                    "Top Demographics,Value,Percentage\nCompany,\nAmazon,10.5%\n",
                )
                .unwrap(),
                "audience_demographics",
            ),
            (
                parse_csv_report(
                    ReportKind::ContentDemographics,
                    "Top Demographics,Value,Percentage\nCompany,Amazon,10.5%\n",
                )
                .unwrap(),
                "content_demographics",
            ),
        ];
        for (report, tag) in samples {
            let json = serde_json::to_value(&report).unwrap();
            assert_eq!(json["report"], tag, "variant {tag} lost its serde tag");
            let round_tripped: LinkedInReport = serde_json::from_value(json).unwrap();
            assert_eq!(round_tripped, report);
        }
    }

    #[test]
    fn load_dir_ingests_exports_in_deterministic_order() {
        let temp = TempDir::new();
        std::fs::write(temp.0.join("engagement-ENGAGEMENT.csv"), ENGAGEMENT_CSV).unwrap();
        std::fs::write(temp.0.join("overall-DISCOVERY.csv"), DISCOVERY_CSV).unwrap();
        std::fs::write(temp.0.join("notes.txt"), b"ignored").unwrap();
        std::fs::write(
            temp.0
                .join("audience demographics-AUDIENCE DEMOGRAPHICS.csv"),
            "Top Demographics,Value,Percentage\nCompany,\nAmazon,10.5%\n",
        )
        .unwrap();

        let messages = load_dir(&temp.0).unwrap();
        assert_eq!(messages.len(), 3, "messages: {messages:?}");

        let tags: Vec<String> = messages
            .iter()
            .map(|message| {
                serde_json::to_value(&message.payload.report).unwrap()["report"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        assert_eq!(
            tags,
            vec!["audience_demographics", "engagement", "discovery"]
        );

        // Determinism of the reports across repeated runs.
        let again = load_dir(&temp.0).unwrap();
        let first_reports: Vec<&LinkedInReport> = messages
            .iter()
            .map(|message| &message.payload.report)
            .collect();
        let second_reports: Vec<&LinkedInReport> = again
            .iter()
            .map(|message| &message.payload.report)
            .collect();
        assert_eq!(first_reports, second_reports);
    }

    #[test]
    fn load_dir_fails_closed_and_tolerates_empty_directories() {
        let empty = TempDir::new();
        assert!(load_dir(&empty.0).unwrap().is_empty());

        let missing =
            std::env::temp_dir().join(format!("theligi-tabular-missing-{}", Uuid::new_v4()));
        let error = load_dir(&missing).unwrap_err();
        assert!(matches!(error, TabularError::Io(_)), "got {error:?}");

        let bad = TempDir::new();
        std::fs::write(bad.0.join("broken-ENGAGEMENT.csv"), "Not-Date,Not-Views\n").unwrap();
        let error = load_dir(&bad.0).unwrap_err();
        assert!(
            matches!(error, TabularError::MissingHeader { .. }),
            "got {error:?}"
        );
    }

    #[test]
    fn oversized_file_fails_closed_before_reading() {
        let temp = TempDir::new();
        // Sparse file: the size is observable via metadata without a 64 MiB
        // write; the pre-flight must refuse before any bytes are read.
        let file = std::fs::File::create(temp.0.join("oversized-ENGAGEMENT.csv")).unwrap();
        file.set_len(MAX_FILE_BYTES as u64 + 1).unwrap();
        let error = load_dir(&temp.0).unwrap_err();
        assert!(
            matches!(
                &error,
                TabularError::FileTooLarge { path, size }
                    if path == "oversized-ENGAGEMENT.csv"
                        && *size == MAX_FILE_BYTES as u64 + 1
            ),
            "got {error:?}"
        );
        // The refusal names the limit, so an operator can act without a
        // legend.
        assert!(
            error
                .to_string()
                .contains(&format!("limit {}", MAX_FILE_BYTES)),
            "display: {error}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn load_dir_skips_non_utf8_names_loudly() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let temp = TempDir::new();
        std::fs::write(temp.0.join("daily-ENGAGEMENT.csv"), ENGAGEMENT_CSV).unwrap();
        // 0xFF is invalid UTF-8 in every encoding: the file must not be
        // silently dropped from the batch.
        std::fs::write(
            temp.0.join(OsStr::from_bytes(b"engagement-\xFF.csv")),
            b"ignored",
        )
        .unwrap();

        let (subscriber, warnings) = WarnCapture::new();
        let messages = tracing::subscriber::with_default(subscriber, || load_dir(&temp.0)).unwrap();

        // The good file still parses; the bad name yields no envelope.
        assert_eq!(messages.len(), 1, "got {messages:?}");
        let warnings = warnings.lock().unwrap();
        assert!(
            warnings.iter().any(|entry| entry.contains('\u{FFFD}')),
            "lossy file name must be reported: {warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|entry| entry.contains("non-utf8 file name")),
            "skip reason must be reported: {warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|entry| entry.contains("skipping tabular export candidate")),
            "skip message must be reported: {warnings:?}"
        );
    }
}
