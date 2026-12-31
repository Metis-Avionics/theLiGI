//! Deterministic parsers for LinkedIn Aggregate Analytics tabular exports.
//!
//! Every entry point is pure (bytes in, typed reports out): no I/O, no store
//! mutation, no environment lookups. Malformed rows, missing headers, and
//! unknown sheet names fail closed as [`crate::TabularError`] instead of
//! yielding partial or fabricated output — as do budget refusals: materialized
//! cells and rows are counted during parsing, and an export over
//! [`crate::MAX_CELL_COUNT`] cells or [`crate::MAX_ROWS_PER_SHEET`] rows
//! (per sheet) is refused whole, never partially parsed.
//!
//! The XLSX path streams cells via calamine's sheet-cell reader instead of
//! materializing a dense workbook range up front, so a hostile 10M-cell sheet
//! or zip-bomb expansion is count-checked as each cell is read.
//!
//! ## Export layouts
//!
//! * discovery — key/value pairs, e.g. `Overall Performance,8/29/2025 - 8/28/2026`
//! * engagement — `Date,Impressions,Engagements` daily series with `M/D/YYYY` dates
//! * top posts / most recent posts — a preamble line, an empty line, then
//!   side-by-side `[Post URL, Post Publish Date, <metric>]` column groups
//! * followers — a `Total followers on <M/D/YYYY>,<count>` total line, an
//!   empty line, then a `Date,New followers` daily series
//! * audience / content demographics — a `Top Demographics,Value,Percentage`
//!   header followed by facet, value, percentage rows
//!
//! Permalink tail convention: `{account}_{slug-1-slug-2-…}-share-{numeric id}-{shorthand}`,
//! from which the numeric post id and the topic slugs are extracted.

use std::path::Path;

use calamine::{Data, DataRef, ExcelDateTime, Range, Reader, Xlsx};
use chrono::{Datelike, Duration, NaiveDate};
use serde::{Deserialize, Serialize};

use crate::{Limits, TabularError};

/// Canonical permalink marker that separates the topic slugs from the post id.
const SHARE_MARKER: &str = "-share-";

/// Description of the side-by-side header groups used in typed errors.
const SIDE_HEADER: &str = "two side-by-side [Post URL, Post Publish Date, metric] column groups";

/// A single LinkedIn post row as extracted from a posts tabular export.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PostPerformance {
    /// Full permalink exactly as it appeared in the export.
    pub post_url: String,
    /// Numeric LinkedIn post id taken from the `-share-<numeric>-<code>` tail.
    pub post_id: String,
    /// Publication date (`M/D/YYYY` in exports).
    pub publish_date: NaiveDate,
    /// Hyphen-separated topic slugs between the account prefix and `-share-`.
    pub topic_slugs: Vec<String>,
    /// Engagement count; `None` when the export does not report it.
    pub engagements: Option<u64>,
    /// Impression count; `None` when the export does not report it.
    pub impressions: Option<u64>,
}

/// The `TOP POSTS` ranking: posts ordered by engagements, alongside posts
/// ordered by impressions (side-by-side column groups in the export).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopPostsReport {
    /// `Engagements` column group, in export order.
    pub by_engagements: Vec<PostPerformance>,
    /// `Impressions` column group, in export order.
    pub by_impressions: Vec<PostPerformance>,
}

/// The `MOST RECENT POSTS` report: the same side-by-side layout as
/// [`TopPostsReport`] but for the most recent reporting period.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MostRecentPosts {
    /// `Engagements` column group, in export order.
    pub by_engagements: Vec<PostPerformance>,
    /// `Impressions` column group, in export order.
    pub by_impressions: Vec<PostPerformance>,
}

/// The `ENGAGEMENT` report: daily impression and engagement counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngagementSeries {
    /// Daily points, in export order.
    pub points: Vec<DailyPoint>,
}

/// One day of the daily engagement series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DailyPoint {
    /// Day of the observation (`M/D/YYYY` in exports).
    pub date: NaiveDate,
    /// Impressions recorded on `date`.
    pub impressions: u64,
    /// Engagements recorded on `date`.
    pub engagements: u64,
}

/// The `FOLLOWERS` report: a follower total plus the daily net-new series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowersSeries {
    /// Follower count as of `total_as_of`.
    pub total_followers: u64,
    /// The `Total followers on <date>` anchor date.
    pub as_of: NaiveDate,
    /// Daily net-new follower counts, in export order.
    pub points: Vec<FollowerPoint>,
}

/// One day of the new-follower series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FollowerPoint {
    /// Day of the observation (`M/D/YYYY` in exports).
    pub date: NaiveDate,
    /// Net-new followers recorded on `date`.
    pub new_followers: u64,
}

/// The `DISCOVERY` report: the export's overall performance window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoverySummary {
    /// Window start date from the `Overall Performance` range.
    pub window_start: NaiveDate,
    /// Window end date from the `Overall Performance` range.
    pub window_end: NaiveDate,
    /// Impression count inside the window.
    pub impressions: u64,
    /// Members reached inside the window.
    pub members_reached: u64,
}

/// A demographics report (audience or content): facet, value, percentage rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DemographicsReport {
    /// Demographic rows, in export order.
    pub rows: Vec<DemographicRow>,
}

/// One row of a demographics report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DemographicRow {
    /// Demographic facet, e.g. `Company` or `Job Title`.
    pub facet: String,
    /// The facet value, e.g. a company name.
    pub value: String,
    /// Percentage parsed from the export. LinkedIn rounds sub-bucket values
    /// below 1% into a `< 1%` bucket; the documented convention approximates
    /// that bucket as `0.5` (half of the bucket's upper bound), e.g. `< 1%`
    /// parses to `0.5` and `1%` to `1.0`.
    pub percentage: f64,
}

/// The parsed payload of one LinkedIn Aggregate Analytics report.
///
/// Serializes with `{"report": "<snake_case variant>", …}` internal tagging.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "report", rename_all = "snake_case")]
pub enum LinkedInReport {
    /// `DISCOVERY` / discovery CSV — the overall performance window.
    Discovery(DiscoverySummary),
    /// `ENGAGEMENT` / engagement CSV — the daily engagement series.
    Engagement(EngagementSeries),
    /// `MOST RECENT POSTS` sheet — most recent posts side-by-side ranking.
    MostRecentPosts(MostRecentPosts),
    /// `TOP POSTS` / top posts CSV — the top posts side-by-side ranking.
    TopPosts(TopPostsReport),
    /// `FOLLOWERS` / followers CSV — follower totals and daily new-followers.
    Followers(FollowersSeries),
    /// `AUDIENCE DEMOGRAPHICS` — audience demographics report.
    AudienceDemographics(DemographicsReport),
    /// `CONTENT DEMOGRAPHICS` — content demographics report.
    ContentDemographics(DemographicsReport),
}

/// The kind of CSV report to parse; the CSV file-name suffix picks the layout.
///
/// `Parse` paths for the `MOST RECENT POSTS` sheet are reachable through
/// [`parse_file_bytes`] (XLSX workbooks or `…-MOST RECENT POSTS.csv` files).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReportKind {
    /// Audience demographics.
    AudienceDemographics,
    /// Content demographics.
    ContentDemographics,
    /// Overall performance window.
    Discovery,
    /// Daily engagement series.
    Engagement,
    /// Follower totals and daily new-follower series.
    Followers,
    /// Top posts side-by-side ranking.
    TopPosts,
}

impl ReportKind {
    /// Canonical snake_case label used in typed errors and messages.
    pub fn label(self) -> &'static str {
        match self {
            Self::AudienceDemographics => "audience_demographics",
            Self::ContentDemographics => "content_demographics",
            Self::Discovery => "discovery",
            Self::Engagement => "engagement",
            Self::Followers => "followers",
            Self::TopPosts => "top_posts",
        }
    }
}

/// Internal parse kind covering all seven export reports (the public
/// [`ReportKind`] dispatch for CSVs excludes `MostRecentPosts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SheetKind {
    Discovery,
    Engagement,
    MostRecentPosts,
    TopPosts,
    Followers,
    AudienceDemographics,
    ContentDemographics,
}

impl SheetKind {
    /// Map an exact (trimmed, uppercase) sheet name or file-name suffix token
    /// to its parse kind, or `None` when it is not a recognized report.
    fn from_sheet_name(name: &str) -> Option<Self> {
        match name.trim() {
            "DISCOVERY" => Some(Self::Discovery),
            "ENGAGEMENT" => Some(Self::Engagement),
            "MOST RECENT POSTS" => Some(Self::MostRecentPosts),
            "TOP POSTS" => Some(Self::TopPosts),
            "FOLLOWERS" => Some(Self::Followers),
            "AUDIENCE DEMOGRAPHICS" => Some(Self::AudienceDemographics),
            "CONTENT DEMOGRAPHICS" => Some(Self::ContentDemographics),
            _ => None,
        }
    }

    /// Canonical snake_case label used in typed errors and messages.
    fn label(self) -> &'static str {
        match self {
            Self::Discovery => "discovery",
            Self::Engagement => "engagement",
            Self::MostRecentPosts => "most_recent_posts",
            Self::TopPosts => "top_posts",
            Self::Followers => "followers",
            Self::AudienceDemographics => "audience_demographics",
            Self::ContentDemographics => "content_demographics",
        }
    }

    /// Derive the parse kind for a [`ReportKind`] CSV dispatch.
    fn from_report_kind(kind: ReportKind) -> Self {
        match kind {
            ReportKind::AudienceDemographics => Self::AudienceDemographics,
            ReportKind::ContentDemographics => Self::ContentDemographics,
            ReportKind::Discovery => Self::Discovery,
            ReportKind::Engagement => Self::Engagement,
            ReportKind::Followers => Self::Followers,
            ReportKind::TopPosts => Self::TopPosts,
        }
    }
}

/// One materialized table row; every cell is trimmed text (`""` is blank).
type Row = Vec<String>;

/// Parse a CSV export of `report` into its typed report payload.
///
/// Pure and deterministic: the same `content` always yields the same report.
/// Layouts are described in the crate documentation of [`LinkedInReport`]:
/// leading blank rows are skipped, an optional single preamble line (present
/// in `…-TOP POSTS.csv` and `…-MOST RECENT POSTS.csv` exports) is tolerated,
/// and data rows stop at the first blank row or end of input.
///
/// Cells are counted while records are materialized; exceeding
/// [`crate::MAX_CELL_COUNT`] across the export or
/// [`crate::MAX_ROWS_PER_SHEET`] rows fails closed with
/// [`TabularError::CellBudgetExceeded`]. The budget bounds the total cell
/// count, not cell length: a large single cell value (even megabytes) stays
/// acceptable because provenance carries the value verbatim.
///
/// # Errors
///
/// Fails closed with [`TabularError::MissingHeader`] when a required header,
/// anchor, or key is absent (including empty input),
/// [`TabularError::MalformedRow`] when a row violates its documented layout,
/// and [`TabularError::CellBudgetExceeded`] when a budget is exceeded (the
/// report `label` identifies the refusing "sheet").
pub fn parse_csv_report(report: ReportKind, content: &str) -> Result<LinkedInReport, TabularError> {
    parse_csv_report_with_limits(report, content, &Limits::global())
}

/// [`parse_csv_report`] with explicit budget [`Limits`].
///
/// The identical parse contract, with the workspace budget overridden for
/// tests and small-scale ingestion; a budget of zero refuses every non-empty
/// export.
///
/// # Errors
///
/// See [`parse_csv_report`].
pub fn parse_csv_report_with_limits(
    report: ReportKind,
    content: &str,
    limits: &Limits,
) -> Result<LinkedInReport, TabularError> {
    let kind = SheetKind::from_report_kind(report);
    let rows = csv_rows(kind.label(), kind.label(), content, limits)?;
    parse_sheet_rows(kind, &rows)
}

/// Parse an `XLSX` aggregate-analytics workbook into one report per sheet.
///
/// Sheets are parsed in workbook order by their exact names: `DISCOVERY`,
/// `ENGAGEMENT`, `MOST RECENT POSTS`, `TOP POSTS`, `FOLLOWERS`,
/// `AUDIENCE DEMOGRAPHICS`, `CONTENT DEMOGRAPHICS`. Cells may hold text or
/// numbers; both are coerced into the documented layouts deterministically.
///
/// Cells are streamed from each sheet and counted while rows materialize,
/// against the workbook's budget (see [`parse_xlsx_with_limits`]).
///
/// # Errors
///
/// Fails closed with [`TabularError::Workbook`] when the workbook cannot be
/// opened or read, [`TabularError::UnsupportedReport`] when the workbook
/// contains a sheet whose (trimmed) name is none of the recognized report
/// names — unknown sheets are never silently skipped — and
/// [`TabularError::CellBudgetExceeded`] when a budget is exceeded.
pub fn parse_xlsx(bytes: &[u8]) -> Result<Vec<LinkedInReport>, TabularError> {
    parse_xlsx_with_limits(bytes, &Limits::global())
}

/// [`parse_xlsx`] with explicit budget [`Limits`].
///
/// The identical parse contract, with the workspace budget overridden for
/// tests and small-scale ingestion; a budget of zero refuses every non-empty
/// sheet.
///
/// # Errors
///
/// See [`parse_xlsx`].
pub fn parse_xlsx_with_limits(
    bytes: &[u8],
    limits: &Limits,
) -> Result<Vec<LinkedInReport>, TabularError> {
    let cursor = std::io::Cursor::new(bytes);
    let opened: Result<Xlsx<std::io::Cursor<&[u8]>>, calamine::XlsxError> = Reader::new(cursor);
    let mut workbook = opened.map_err(|error| TabularError::Workbook(error.to_string()))?;
    let mut reports = Vec::new();
    let mut remaining_cells = limits.cells_per_export;
    for name in workbook.sheet_names() {
        let Some(kind) = SheetKind::from_sheet_name(&name) else {
            return Err(TabularError::UnsupportedReport(name));
        };
        let label = kind.label();
        let rows = bounded_sheet_rows(&mut workbook, &name, label, limits, &mut remaining_cells)?;
        reports.push(parse_sheet_rows(kind, &rows)?);
    }
    Ok(reports)
}

/// Stream one worksheet's cells under the budget and materialize its rows.
///
/// The workbook cell budget (`remaining_cells`, in dense materialized cells
/// across sheets) is enforced three times over, fail-closed:
///
/// 1. *before streaming*, against the sheet's declared area — this is what
///    refuses a hostile `<dimension ref="A1:ZZZ…"/>` inflation before any
///    stream is touched;
/// 2. *while streaming*, against the running occupied row/column span (which
///    bounds the dense materialization of the cells actually present), so a
///    sheet whose declared area lies smaller than its stream still refuses at
///    the budget instead of expanding;
/// 3. calamine's own `MAX_CELLS` dense-range backstop, surfaced as the same
///    typed error should custom [`Limits`] exceed it.
///
/// The resulting rows are exactly what the previous `worksheet_range` based
/// materialization produced: a dense grid anchored at the first non-empty
/// cell, blank cells as `""`, blank inner rows preserved (an empty sheet
/// materializes no rows). Cell values are converted per streamed cell, so
/// calamine never holds more than one cell plus the budgeted rows.
fn bounded_sheet_rows(
    workbook: &mut Xlsx<std::io::Cursor<&[u8]>>,
    sheet_name: &str,
    label: &'static str,
    limits: &Limits,
    remaining_cells: &mut usize,
) -> Result<Vec<Row>, TabularError> {
    let mut cell_reader = match workbook.worksheet_cells_reader(sheet_name) {
        Ok(reader) => reader,
        Err(calamine::XlsxError::NotAWorksheet(kind)) => {
            // Parity with the previous worksheet_range behavior: the sheet is
            // logged and materialized as empty (which then fails closed in
            // the per-report parser).
            tracing::warn!(
                sheet = %sheet_name,
                kind = %kind,
                "sheet is not a worksheet; materializing as empty",
            );
            return Ok(Vec::new());
        }
        Err(error) => return Err(TabularError::Workbook(error.to_string())),
    };

    // (1) Pre-flight the declared area before any cell stream.
    let dimensions = cell_reader.dimensions();
    let declared_rows = u64::from(dimensions.end.0.saturating_sub(dimensions.start.0)) + 1;
    if declared_rows > limits.rows_per_sheet as u64 {
        return Err(TabularError::CellBudgetExceeded {
            path_or_sheet: sheet_name.to_string(),
            count: usize::try_from(declared_rows).unwrap_or(usize::MAX),
        });
    }
    if dimensions.len() > usize::MAX as u64 || dimensions.len() > *remaining_cells as u64 {
        return Err(TabularError::CellBudgetExceeded {
            path_or_sheet: sheet_name.to_string(),
            count: usize::try_from(dimensions.len()).unwrap_or(usize::MAX),
        });
    }

    // (2) Stream the occupied cells with exact span accounting.
    let mut occupied: Vec<calamine::Cell<Data>> = Vec::new();
    let (mut min_row, mut max_row, mut min_col, mut max_col) =
        (u32::MAX, u32::MIN, u32::MAX, u32::MIN);
    loop {
        let cell = match cell_reader.next_cell() {
            Ok(Some(cell)) => cell,
            Ok(None) => break,
            Err(error) => return Err(TabularError::Workbook(error.to_string())),
        };
        if let DataRef::Empty = cell.get_value() {
            continue; // blank cells are not occupied; the dense grid pads them
        }
        let (row, column) = cell.get_position();
        min_row = min_row.min(row);
        max_row = max_row.max(row);
        min_col = min_col.min(column);
        max_col = max_col.max(column);
        let row_span = u64::from(max_row - min_row) + 1;
        let column_span = u64::from(max_col - min_col) + 1;
        if row_span > limits.rows_per_sheet as u64 {
            return Err(TabularError::CellBudgetExceeded {
                path_or_sheet: sheet_name.to_string(),
                count: usize::try_from(row_span).unwrap_or(usize::MAX),
            });
        }
        let projected = row_span * column_span;
        if projected > *remaining_cells as u64 {
            return Err(TabularError::CellBudgetExceeded {
                path_or_sheet: sheet_name.to_string(),
                count: usize::try_from(projected).unwrap_or(usize::MAX),
            });
        }
        occupied.push(calamine::Cell::new(
            (row, column),
            Data::from(cell.get_value().clone()),
        ));
    }

    // (3) Densify exactly as the previous worksheet_range path did, charging
    // the workbook budget with the materialized dense cells.
    let range =
        Range::from_sparse(occupied).map_err(|exceeded| TabularError::CellBudgetExceeded {
            path_or_sheet: sheet_name.to_string(),
            count: exceeded.requested,
        })?;
    let (height, width) = range.get_size();
    *remaining_cells = remaining_cells.saturating_sub(height * width);
    sheet_rows(&range, label)
}

/// Parse one file (by file `name` and raw `bytes`) into its reports.
///
/// * `.csv` — the file name must end in `…-<REPORT NAME>.csv` where
///   `<REPORT NAME>` matches an XLSX sheet name (e.g.
///   `top posts-TOP POSTS.csv`); case of the token is not significant.
/// * `.xlsx` — dispatched to [`parse_xlsx`].
/// * anything else fails closed as [`TabularError::UnknownExtension`].
///
/// # Errors
///
/// See [`parse_csv_report`]/[`parse_xlsx`] plus the extension and suffix
/// failures described above and [`TabularError::InvalidEncoding`]; a cell or
/// row budget refusal names the export file for CSVs and the sheet for
/// workbooks.
pub fn parse_file_bytes(name: &str, bytes: &[u8]) -> Result<Vec<LinkedInReport>, TabularError> {
    let lower_name = name.to_ascii_lowercase();
    let path = Path::new(&lower_name);
    let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
        return Err(TabularError::UnknownExtension(name.to_string()));
    };
    match extension {
        "csv" => {
            let stem = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("");
            let Some((_, token)) = stem.rsplit_once('-') else {
                return Err(TabularError::UnsupportedReport(name.to_string()));
            };
            let token = token.trim().to_ascii_uppercase();
            let kind = SheetKind::from_sheet_name(&token)
                .ok_or_else(|| TabularError::UnsupportedReport(token.clone()))?;
            let limits = Limits::global();
            let text = std::str::from_utf8(bytes)
                .map_err(|error| TabularError::InvalidEncoding(error.to_string()))?;
            let rows = csv_rows(kind.label(), name, text, &limits)?;
            Ok(vec![parse_sheet_rows(kind, &rows)?])
        }
        "xlsx" => parse_xlsx(bytes),
        _ => Err(TabularError::UnknownExtension(name.to_string())),
    }
}

/// Dispatch materialized rows to the per-report parser.
fn parse_sheet_rows(kind: SheetKind, rows: &[Row]) -> Result<LinkedInReport, TabularError> {
    let label = kind.label();
    match kind {
        SheetKind::Discovery => Ok(LinkedInReport::Discovery(parse_discovery(label, rows)?)),
        SheetKind::Engagement => Ok(LinkedInReport::Engagement(parse_engagement(label, rows)?)),
        SheetKind::TopPosts => {
            let (by_engagements, by_impressions) = parse_side_by_side(label, rows)?;
            Ok(LinkedInReport::TopPosts(TopPostsReport {
                by_engagements,
                by_impressions,
            }))
        }
        SheetKind::MostRecentPosts => {
            let (by_engagements, by_impressions) = parse_side_by_side(label, rows)?;
            Ok(LinkedInReport::MostRecentPosts(MostRecentPosts {
                by_engagements,
                by_impressions,
            }))
        }
        SheetKind::Followers => Ok(LinkedInReport::Followers(parse_followers(label, rows)?)),
        SheetKind::AudienceDemographics => Ok(LinkedInReport::AudienceDemographics(
            parse_demographics(label, rows)?,
        )),
        SheetKind::ContentDemographics => Ok(LinkedInReport::ContentDemographics(
            parse_demographics(label, rows)?,
        )),
    }
}

/// Read all CSV records into trimmed materialized [`Row`]s, counting the
/// materialized rows and cells against `limits` as they are materialized.
///
/// `label` anchors [`TabularError::MalformedRow`] row reporting;
/// `sheet_id`, typed as the [`TabularError::CellBudgetExceeded`] sheet
/// identity, is the file name for file-routed exports and the report label
/// otherwise.
fn csv_rows(
    label: &'static str,
    sheet_id: &str,
    content: &str,
    limits: &Limits,
) -> Result<Vec<Row>, TabularError> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(content.as_bytes());
    let mut rows = Vec::new();
    let mut cells = 0usize;
    for record in reader.records() {
        let record = match record {
            Ok(record) => record,
            Err(error) => {
                return Err(match error.into_kind() {
                    csv::ErrorKind::Io(io) => TabularError::Io(io),
                    other => TabularError::MalformedRow {
                        report: label.to_string(),
                        reason: format!("csv read failure: {other:?}"),
                    },
                });
            }
        };
        if rows.len() + 1 > limits.rows_per_sheet {
            return Err(TabularError::CellBudgetExceeded {
                path_or_sheet: sheet_id.to_string(),
                count: rows.len() + 1,
            });
        }
        if cells + record.len() > limits.cells_per_export {
            return Err(TabularError::CellBudgetExceeded {
                path_or_sheet: sheet_id.to_string(),
                count: cells + record.len(),
            });
        }
        rows.push(
            record
                .iter()
                .map(|field| field.trim().to_string())
                .collect(),
        );
        cells += record.len();
    }
    Ok(rows)
}

/// Materialize an XLSX [`Range`] into trimmed [`Row`]s, coercing cells.
fn sheet_rows(range: &Range<Data>, label: &'static str) -> Result<Vec<Row>, TabularError> {
    let mut rows = Vec::new();
    for (row_index, cells) in range.rows().enumerate() {
        let mut row = Vec::new();
        for cell in cells {
            let text = cell_to_string(cell).map_err(|reason| TabularError::MalformedRow {
                report: label.to_string(),
                reason: format!("row {}: {reason}", row_index + 1),
            })?;
            row.push(text.unwrap_or_default().trim().to_string());
        }
        rows.push(row);
    }
    Ok(rows)
}

/// Coerce an XLSX cell into plain text; `Ok(None)` marks a blank cell.
///
/// Numbers and booleans become their text form, and date-typed cells are
/// rendered as `M/D/YYYY` text via the standard Excel 1900-system epoch
/// (1899-12-30; serials below 61, i.e. before March 1900, are not
/// representable and fail closed). Anything else (error cells, durations,
/// non-finite numbers) fails closed.
fn cell_to_string(cell: &Data) -> Result<Option<String>, String> {
    match cell {
        Data::Empty => Ok(None),
        Data::String(value) | Data::DateTimeIso(value) | Data::DurationIso(value) => {
            Ok(Some(value.clone()))
        }
        Data::Int(value) => Ok(Some(value.to_string())),
        Data::Float(value) => float_cell(*value),
        Data::Bool(value) => Ok(Some(value.to_string())),
        Data::DateTime(value) => excel_date_cell(value),
        Data::Error(value) => Err(format!("cell holds an error value: {value:?}")),
    }
}

/// Render a finite numeric cell; integral values lose their `.0` suffix.
fn float_cell(value: f64) -> Result<Option<String>, String> {
    if !value.is_finite() || value.abs() > 1.0e15 {
        return Err(format!("{value} is not a representable numeric cell"));
    }
    if value == value.trunc() {
        return Ok(Some((value as i64).to_string()));
    }
    Ok(Some(value.to_string()))
}

/// Render a date-typed cell (1900 system) as `M/D/YYYY` text.
fn excel_date_cell(value: &ExcelDateTime) -> Result<Option<String>, String> {
    if !value.is_datetime() {
        return Err("cell holds a time duration; dates are required".to_string());
    }
    let serial = value.as_f64();
    if serial != serial.trunc() || !(61.0..=4.0e6).contains(&serial) {
        return Err(format!(
            "cell serial date {serial} is not a 1900-system date"
        ));
    }
    let date = NaiveDate::from_ymd_opt(1899, 12, 30)
        .and_then(|epoch| epoch.checked_add_signed(Duration::days(serial as i64)))
        .ok_or_else(|| format!("cell serial date {serial} overflows"))?;
    Ok(Some(format!(
        "{}/{}/{}",
        date.month(),
        date.day(),
        date.year()
    )))
}

/// Parse the side-by-side posts groups (top posts / most recent posts).
///
/// The header row anchors the column groups by name: every `Post URL` anchor
/// is followed by `Post Publish Date` and then a metric column named
/// `Engagements` or `Impressions`. Column positions are never hardcoded, so
/// padding columns between the two groups do not matter.
fn parse_side_by_side(
    label: &'static str,
    rows: &[Row],
) -> Result<(Vec<PostPerformance>, Vec<PostPerformance>), TabularError> {
    let mut index = skip_blanks(rows, 0);
    if index >= rows.len() || !is_side_by_side_header(&rows[index]) {
        index = skip_blanks(rows, index + 1); // the preamble line
    }
    if index >= rows.len() || !is_side_by_side_header(&rows[index]) {
        return Err(missing_col(label, SIDE_HEADER));
    }
    let groups = side_by_side_groups(label, &rows[index])?;

    let mut by_engagements = Vec::new();
    let mut by_impressions = Vec::new();
    for (offset, row) in rows.iter().enumerate().skip(skip_blanks(rows, index + 1)) {
        if is_blank_row(row) {
            break; // data stops at the first blank row or end of input
        }
        let row_number = offset + 1;
        for &(anchor, metric) in &groups {
            let url = cell(row, anchor);
            let date = cell(row, anchor + 1);
            let metric_cell = cell(row, anchor + 2);
            if url.is_empty() && date.is_empty() && metric_cell.is_empty() {
                continue; // empty padding group in this row
            }
            if url.is_empty() {
                return Err(malformed(label, row_number, {
                    if date.is_empty() && metric_cell.is_empty() {
                        "missing post url in an otherwise populated group".to_string()
                    } else {
                        format!("missing post url beside date {date:?} and metric {metric_cell:?}")
                    }
                }));
            }
            let mut post = post_performance(label, row_number, url, date)?;
            match metric {
                SideMetric::Engagements => {
                    post.engagements = metric_value(label, row_number, metric_cell)?;
                    by_engagements.push(post);
                }
                SideMetric::Impressions => {
                    post.impressions = metric_value(label, row_number, metric_cell)?;
                    by_impressions.push(post);
                }
            }
        }
    }
    Ok((by_engagements, by_impressions))
}

/// Metric column kinds inside a side-by-side header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SideMetric {
    Engagements,
    Impressions,
}

/// Locate the `[Post URL, Post Publish Date, metric]` groups in a header.
fn side_by_side_groups(
    label: &'static str,
    header: &Row,
) -> Result<Vec<(usize, SideMetric)>, TabularError> {
    let mut groups = Vec::new();
    for (index, headline) in header.iter().enumerate() {
        if !headline.eq_ignore_ascii_case("post url") {
            continue;
        }
        if !cell(header, index + 1).eq_ignore_ascii_case("post publish date") {
            return Err(missing_col(label, "post publish date"));
        }
        let metric_headline = cell(header, index + 2);
        if metric_headline.is_empty() {
            return Err(missing_col(
                label,
                "metric column (Engagements or Impressions)",
            ));
        }
        let metric = if metric_headline.eq_ignore_ascii_case("engagements") {
            SideMetric::Engagements
        } else if metric_headline.eq_ignore_ascii_case("impressions") {
            SideMetric::Impressions
        } else {
            return Err(malformed(
                label,
                0,
                format!(
                    "unsupported metric column {metric_headline:?}; expected 'Engagements' or 'Impressions'"
                ),
            ));
        };
        groups.push((index, metric));
    }
    if groups.len() != 2
        || groups
            .iter()
            .filter(|&&(_, metric)| metric == SideMetric::Engagements)
            .count()
            != 1
    {
        return Err(missing_col(label, SIDE_HEADER));
    }
    Ok(groups)
}

/// Is this row the side-by-side header (at least two `Post URL` anchors)?
fn is_side_by_side_header(row: &Row) -> bool {
    count_of(row, "post url") >= 2
}

/// Build a `PostPerformance` from the permalink and publish-date cells.
fn post_performance(
    label: &'static str,
    row_number: usize,
    url: &str,
    date: &str,
) -> Result<PostPerformance, TabularError> {
    let (post_id, topic_slugs) =
        extract_post_identity(url).map_err(|reason| malformed(label, row_number, reason))?;
    let publish_date = parse_mdy(date).ok_or_else(|| {
        malformed(
            label,
            row_number,
            format!("unparsable publish date {date:?}; expected M/D/YYYY"),
        )
    })?;
    Ok(PostPerformance {
        post_url: url.to_string(),
        post_id,
        publish_date,
        topic_slugs,
        engagements: None,
        impressions: None,
    })
}

/// Parse one metric cell for a side-by-side group; blank means unreported.
fn metric_value(
    label: &'static str,
    row_number: usize,
    text: &str,
) -> Result<Option<u64>, TabularError> {
    if text.is_empty() {
        return Ok(None);
    }
    parse_u64(text)
        .map(Some)
        .ok_or_else(|| malformed(label, row_number, format!("unparsable metric {text:?}")))
}

/// Parse the `ENGAGEMENT` daily series.
fn parse_engagement(label: &'static str, rows: &[Row]) -> Result<EngagementSeries, TabularError> {
    let anchors = ["date", "impressions", "engagements"];
    let header_position =
        header_row_position(rows, label, &anchors, "date / impressions / engagements")?;
    let header = &rows[header_position];
    let date_column = column_index(header, "date").ok_or_else(|| missing_col(label, "date"))?;
    let impressions_column =
        column_index(header, "impressions").ok_or_else(|| missing_col(label, "impressions"))?;
    let engagements_column =
        column_index(header, "engagements").ok_or_else(|| missing_col(label, "engagements"))?;

    let mut points = Vec::new();
    for (index, row) in rows.iter().enumerate().skip(header_position + 1) {
        if is_blank_row(row) {
            break; // data stops at the first blank row or end of input
        }
        let row_number = index + 1;
        let date = parse_mdy(cell(row, date_column)).ok_or_else(|| {
            malformed(
                label,
                row_number,
                format!("missing or unparsable date {:?}", cell(row, date_column)),
            )
        })?;
        let impressions = parse_u64(cell(row, impressions_column)).ok_or_else(|| {
            malformed(
                label,
                row_number,
                format!(
                    "missing or unparsable impressions {:?}",
                    cell(row, impressions_column)
                ),
            )
        })?;
        let engagements = parse_u64(cell(row, engagements_column)).ok_or_else(|| {
            malformed(
                label,
                row_number,
                format!(
                    "missing or unparsable engagements {:?}",
                    cell(row, engagements_column)
                ),
            )
        })?;
        points.push(DailyPoint {
            date,
            impressions,
            engagements,
        });
    }
    Ok(EngagementSeries { points })
}

/// Parse the `FOLLOWERS` total line plus daily new-follower series.
fn parse_followers(label: &'static str, rows: &[Row]) -> Result<FollowersSeries, TabularError> {
    const TOTAL_PREFIX: &str = "Total followers on ";
    const TOTAL_HEADER: &str = "Total followers on <M/D/YYYY>,<count>";
    const SERIES_HEADER: &str = "date / new followers";

    let (total_position, total_date_text) = {
        let mut index = skip_blanks(rows, 0);
        loop {
            if index >= rows.len() {
                return Err(missing_col(label, TOTAL_HEADER));
            }
            if let Some(rest) = strip_ascii_case_prefix(cell(&rows[index], 0), TOTAL_PREFIX) {
                break (index, rest);
            }
            index += 1;
        }
    };
    let total_as_of = parse_mdy(total_date_text).ok_or_else(|| {
        malformed(
            label,
            total_position + 1,
            format!("unparsable follower-as-of date {total_date_text:?}; expected M/D/YYYY"),
        )
    })?;
    let total_cell = cell(&rows[total_position], 1);
    let total_followers = parse_u64(total_cell).ok_or_else(|| {
        malformed(
            label,
            total_position + 1,
            format!("missing or unparsable follower total {total_cell:?}"),
        )
    })?;

    let anchors = ["date", "new followers"];
    let header_position = header_row_position(rows, label, &anchors, SERIES_HEADER)?;
    let header = &rows[header_position];
    let date_column = column_index(header, "date").ok_or_else(|| missing_col(label, "date"))?;
    let count_column =
        column_index(header, "new followers").ok_or_else(|| missing_col(label, "new followers"))?;

    let mut points = Vec::new();
    for (index, row) in rows.iter().enumerate().skip(header_position + 1) {
        if is_blank_row(row) {
            break;
        }
        let row_number = index + 1;
        let date = parse_mdy(cell(row, date_column)).ok_or_else(|| {
            malformed(
                label,
                row_number,
                format!("missing or unparsable date {:?}", cell(row, date_column)),
            )
        })?;
        let count = cell(row, count_column);
        let new_followers = parse_u64(count).ok_or_else(|| {
            malformed(
                label,
                row_number,
                format!("missing or unparsable new-follower count {count:?}"),
            )
        })?;
        points.push(FollowerPoint {
            date,
            new_followers,
        });
    }
    Ok(FollowersSeries {
        total_followers,
        as_of: total_as_of,
        points,
    })
}

/// Parse the `DISCOVERY` key/value pair summary.
///
/// Required keys are `Overall Performance` (an `M/D/YYYY - M/D/YYYY` window),
/// `Impressions`, and `Members reached`. Unknown keys are tolerated (exports
/// add non-canonical metrics); duplicated keys must agree or the export fails
/// closed. Case of the keys is not significant.
fn parse_discovery(label: &'static str, rows: &[Row]) -> Result<DiscoverySummary, TabularError> {
    let mut window: Option<(NaiveDate, NaiveDate)> = None;
    let mut impressions: Option<u64> = None;
    let mut members_reached: Option<u64> = None;
    for (index, row) in rows.iter().enumerate() {
        if is_blank_row(row) {
            continue;
        }
        let row_number = index + 1;
        let key = cell(row, 0);
        let value = cell(row, 1);
        if key.eq_ignore_ascii_case("Overall Performance") {
            let (start, end) = parse_date_range(value).ok_or_else(|| {
                malformed(
                    label,
                    row_number,
                    format!(
                        "unparsable performance window {value:?}; expected 'M/D/YYYY - M/D/YYYY'"
                    ),
                )
            })?;
            if window
                .replace((start, end))
                .is_some_and(|previous| previous != (start, end))
            {
                return Err(malformed(
                    label,
                    row_number,
                    "conflicting duplicate 'Overall Performance' window",
                ));
            }
        } else if key.eq_ignore_ascii_case("Impressions") {
            let parsed = parse_u64(value).ok_or_else(|| {
                malformed(
                    label,
                    row_number,
                    format!("unparsable impressions {value:?}"),
                )
            })?;
            if impressions
                .replace(parsed)
                .is_some_and(|previous| previous != parsed)
            {
                return Err(malformed(
                    label,
                    row_number,
                    format!("conflicting duplicate 'Impressions' value {value:?}"),
                ));
            }
        } else if key.eq_ignore_ascii_case("Members reached") {
            let parsed = parse_u64(value).ok_or_else(|| {
                malformed(
                    label,
                    row_number,
                    format!("unparsable members reached {value:?}"),
                )
            })?;
            if members_reached
                .replace(parsed)
                .is_some_and(|previous| previous != parsed)
            {
                return Err(malformed(
                    label,
                    row_number,
                    format!("conflicting duplicate 'Members reached' value {value:?}"),
                ));
            }
        }
    }
    let (window_start, window_end) =
        window.ok_or_else(|| missing_col(label, "Overall Performance"))?;
    let impressions = impressions.ok_or_else(|| missing_col(label, "Impressions"))?;
    let members_reached = members_reached.ok_or_else(|| missing_col(label, "Members reached"))?;
    Ok(DiscoverySummary {
        window_start,
        window_end,
        impressions,
        members_reached,
    })
}

/// Split an `M/D/YYYY - M/D/YYYY` window into its start and end dates.
fn parse_date_range(value: &str) -> Option<(NaiveDate, NaiveDate)> {
    let (start, end) = value.split_once('-')?;
    Some((parse_mdy(start)?, parse_mdy(end)?))
}

/// Parse a `Top Demographics,Value,Percentage` demographics table.
///
/// Rows with one populated cell announce the facet for the following rows
/// (blank rows between facet sections are tolerated); rows with two cells are
/// `[value, percentage]` continuations and rows with three cells are
/// `[facet, value, percentage]`. Rows with more than three populated cells
/// fail closed.
fn parse_demographics(
    label: &'static str,
    rows: &[Row],
) -> Result<DemographicsReport, TabularError> {
    let anchors = ["top demographics", "value", "percentage"];
    let header_position = header_row_position(
        rows,
        label,
        &anchors,
        "top demographics / value / percentage",
    )?;
    let mut parsed_rows = Vec::new();
    let mut facet: Option<String> = None;
    for (index, row) in rows.iter().enumerate().skip(header_position + 1) {
        if is_blank_row(row) {
            continue;
        }
        let row_number = index + 1;
        let populated = row.iter().filter(|field| !field.is_empty()).count();
        match populated {
            0 => continue,
            1 => facet = Some(cell(row, 0).to_string()),
            2 | 3 => {
                let (row_facet, value, percentage_cell) = if populated == 2 {
                    (None, cell(row, 0), cell(row, 1))
                } else {
                    (Some(cell(row, 0)), cell(row, 1), cell(row, 2))
                };
                let facet_name = match row_facet {
                    Some(explicit) if !explicit.is_empty() => explicit.to_string(),
                    _ => facet.clone().ok_or_else(|| {
                        malformed(
                            label,
                            row_number,
                            "value row precedes any demographics facet",
                        )
                    })?,
                };
                if value.is_empty() {
                    return Err(malformed(label, row_number, "empty demographics value"));
                }
                let percentage = parse_percentage(percentage_cell)
                    .map_err(|reason| malformed(label, row_number, reason))?;
                parsed_rows.push(DemographicRow {
                    facet: facet_name,
                    value: value.to_string(),
                    percentage,
                });
            }
            _ => {
                return Err(malformed(
                    label,
                    row_number,
                    format!("unexpected demographics row with {populated} populated cells"),
                ));
            }
        }
    }
    Ok(DemographicsReport { rows: parsed_rows })
}

/// Extract the numeric post id and topic slugs from a LinkedIn permalink.
///
/// The tail after the last `/` follows
/// `{account}_{slug-1-slug-2-…}-share-{numeric id}-{shorthand}`; any query or
/// fragment and the trailing `{shorthand}` are ignored. The first `-share-`
/// marker wins, the id must be all digits, and non-share permalinks fail
/// closed.
fn extract_post_identity(post_url: &str) -> Result<(String, Vec<String>), String> {
    let bare = post_url.split(['?', '#']).next().unwrap_or(post_url);
    let tail = bare.rsplit('/').next().unwrap_or("");
    let slug_part = tail.split_once('_').map(|(_, rest)| rest).unwrap_or(tail);
    let Some((slugs, share_part)) = slug_part.split_once(SHARE_MARKER) else {
        return Err(format!(
            "post url {post_url:?} is missing a {SHARE_MARKER:?} permalink marker"
        ));
    };
    let id = share_part.split('-').next().unwrap_or("");
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!(
            "post url {post_url:?} does not end in '{SHARE_MARKER}<numeric id>'"
        ));
    }
    let slugs = slugs
        .split('-')
        .filter(|slug| !slug.is_empty())
        .map(str::to_string)
        .collect();
    Ok((id.to_string(), slugs))
}

/// Parse an `M/D/YYYY` date (`8/29/2025`); zero-padded parts are accepted.
fn parse_mdy(text: &str) -> Option<NaiveDate> {
    let mut parts = text.trim().split('/');
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    let year: i32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || year <= 0 || !(1..=12).contains(&month) {
        return None;
    }
    NaiveDate::from_ymd_opt(year, month, day)
}

/// Parse a base-10 unsigned count, tolerating `,` thousands separators.
fn parse_u64(text: &str) -> Option<u64> {
    text.trim().replace(',', "").parse().ok()
}

/// Parse a percentage cell.
///
/// Trailing `%` is optional and values must be finite and non-negative. A
/// sub-bucket `< x%` is approximated as `x / 2.0` (the documented bucket
/// convention: `< 1%` parses to `0.5`).
fn parse_percentage(text: &str) -> Result<f64, String> {
    let invalid = || format!("invalid percentage {text:?}");
    let trimmed = text.trim();
    let trimmed = trimmed.strip_suffix('%').map(str::trim).unwrap_or(trimmed);
    let value = if let Some(bounded) = trimmed.strip_prefix('<') {
        bound_half(value_parse(bounded).ok_or_else(invalid)?)
    } else {
        value_parse(trimmed).ok_or_else(invalid)?
    };
    Ok(value)
}

/// Parse a bare percentage number without its `%` marker.
fn value_parse(text: &str) -> Option<f64> {
    let value: f64 = text.trim().parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    Some(value)
}

/// Halve a `< x%` bucket bound; the result stays finite and non-negative.
fn bound_half(bound: f64) -> f64 {
    bound / 2.0
}

/// First index in `row` whose trimmed cell equals `name` (case-insensitive).
fn column_index(row: &Row, name: &str) -> Option<usize> {
    row.iter()
        .position(|field| field.eq_ignore_ascii_case(name))
}

/// Number of cells in `row` equal to `name` (case-insensitive).
fn count_of(row: &Row, name: &str) -> usize {
    row.iter()
        .filter(|field| field.eq_ignore_ascii_case(name))
        .count()
}

/// Do all `anchors` appear as cells in `row` (case-insensitive)?
fn has_all(row: &Row, anchors: &[&str]) -> bool {
    anchors
        .iter()
        .all(|anchor| column_index(row, anchor).is_some())
}

/// Locate the header row: skip blanks, tolerate one preamble row, and require
/// the next non-blank row to carry all `anchors`.
fn header_row_position(
    rows: &[Row],
    label: &'static str,
    anchors: &[&str],
    header_description: &str,
) -> Result<usize, TabularError> {
    let expected = format!("{header_description} (columns {anchors:?})");
    let mut index = skip_blanks(rows, 0);
    if index >= rows.len() {
        return Err(missing_col(label, &expected));
    }
    if !has_all(&rows[index], anchors) {
        index = skip_blanks(rows, index + 1);
    }
    if index >= rows.len() || !has_all(&rows[index], anchors) {
        return Err(missing_col(label, &expected));
    }
    Ok(index)
}

/// Skip blank rows starting at `index`; returns `rows.len()` at end of input.
fn skip_blanks(rows: &[Row], mut index: usize) -> usize {
    while index < rows.len() && is_blank_row(&rows[index]) {
        index += 1;
    }
    index
}

/// Is every cell in `row` blank?
fn is_blank_row(row: &Row) -> bool {
    row.iter().all(|field| field.is_empty())
}

/// Cell at `index`, or `""` when the row is shorter than the header.
fn cell(row: &Row, index: usize) -> &str {
    row.get(index).map(String::as_str).unwrap_or("")
}

/// Does `text` start with `prefix` ignoring ASCII case, and its remainder?
fn strip_ascii_case_prefix<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let bytes = text.as_bytes();
    if bytes.len() >= prefix.len() && bytes[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    {
        text.get(prefix.len()..)
    } else {
        None
    }
}

/// Build a [`TabularError::MalformedRow`] for `label` at 1-based `row_number`.
fn malformed(
    label: &'static str,
    row_number: usize,
    reason: impl std::fmt::Display,
) -> TabularError {
    TabularError::MalformedRow {
        report: label.to_string(),
        reason: format!("row {row_number}: {reason}"),
    }
}

/// Build a [`TabularError::MissingHeader`] for `label`.
fn missing_col(label: &'static str, header: &str) -> TabularError {
    TabularError::MissingHeader {
        report: label.to_string(),
        header: header.to_string(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use crate::MAX_CELL_COUNT;
    use proptest::prelude::*;

    const TOP_POSTS_CSV: &str = "Maximum of 50 posts per group.\n\n\
        Post URL,Post Publish Date,Engagements,,,Post URL,Post Publish Date,Impressions\n\
        https://www.linkedin.com/posts/raliane_dataengineering-softwarearchitecture-systemsthinking-share-7486118749298998242-8QlO,8/29/2025,34,,,https://www.linkedin.com/posts/raliane_dataengineering-softwarearchitecture-systemsthinking-share-7486118749298998242-8QlO,8/29/2025,1204\n\
        https://www.linkedin.com/posts/raliane_systemsthinking-share-7486119505490382848-aQlO,8/28/2025,12,,,https://www.linkedin.com/posts/raliane_systemsthinking-share-7486119505490382848-aQlO,8/28/2025,486\n\n";

    const ENGAGEMENT_CSV: &str =
        "Date,Impressions,Engagements\n8/29/2025,1204,34\n8/30/2025,986,21\n";

    const FOLLOWERS_CSV: &str =
        "Total followers on 8/29/2025,1876\n\nDate,New followers\n8/29/2025,7\n8/30/2025,5\n";

    const DISCOVERY_CSV: &str =
        "Overall Performance,8/29/2025 - 8/28/2026\nImpressions,69371\nMembers reached,30164\n";

    const AUDIENCE_DEMOGRAPHICS_CSV: &str = "Top Demographics,Value,Percentage\n\
        Company,\nAmazon,10.5%\nMicrosoft Corp,1%\nContoso,< 1%\n\n\
        Job Title,\nSoftware Engineer,25%\n";

    const CONTENT_DEMOGRAPHICS_CSV: &str = "Top Demographics,Value,Percentage\n\
        Company,Amazon,10.5%\nCountry,United States,5%\n";

    #[test]
    fn top_posts_parses_both_side_by_side_groups() {
        let report = parse_csv_report(ReportKind::TopPosts, TOP_POSTS_CSV).unwrap();
        let LinkedInReport::TopPosts(top) = report else {
            panic!("expected top posts report, got {report:?}");
        };
        assert_eq!(top.by_engagements.len(), 2);
        assert_eq!(top.by_impressions.len(), 2);
        let first = &top.by_engagements[0];
        assert_eq!(first.post_id, "7486118749298998242");
        assert_eq!(
            first.topic_slugs,
            vec!["dataengineering", "softwarearchitecture", "systemsthinking"]
        );
        assert_eq!(
            first.publish_date,
            NaiveDate::from_ymd_opt(2025, 8, 29).unwrap()
        );
        assert_eq!(first.engagements, Some(34));
        assert_eq!(first.impressions, None);
        let second = &top.by_engagements[1];
        assert_eq!(second.post_id, "7486119505490382848");
        assert_eq!(second.topic_slugs, vec!["systemsthinking"]);
        assert_eq!(second.engagements, Some(12));
        assert_eq!(top.by_impressions[0].impressions, Some(1204));
        assert_eq!(top.by_impressions[0].engagements, None);
        assert_eq!(top.by_impressions[1].impressions, Some(486));
    }

    #[test]
    fn top_posts_accepts_header_without_preamble() {
        let header_first = TOP_POSTS_CSV
            .lines()
            .skip(2)
            .collect::<Vec<_>>()
            .join("\r\n");
        let report = parse_csv_report(ReportKind::TopPosts, &header_first).unwrap();
        assert!(matches!(report, LinkedInReport::TopPosts(_)));
    }

    #[test]
    fn most_recent_posts_is_a_distinct_variant() {
        let reports = parse_file_bytes(
            "most recent posts-MOST RECENT POSTS.csv",
            TOP_POSTS_CSV.as_bytes(),
        )
        .unwrap();
        assert_eq!(reports.len(), 1);
        assert!(matches!(reports[0], LinkedInReport::MostRecentPosts(_)));
    }

    #[test]
    fn top_posts_missing_header_fails_closed() {
        let error = parse_csv_report(ReportKind::TopPosts, "Maximum of 50 posts per group.\n\n")
            .unwrap_err();
        assert!(
            matches!(error, TabularError::MissingHeader { .. }),
            "got {error:?}"
        );
    }

    #[test]
    fn top_posts_bad_number_fails_closed() {
        let text = TOP_POSTS_CSV.replace("8/29/2025,34", "8/29/2025,lots");
        let error = parse_csv_report(ReportKind::TopPosts, &text).unwrap_err();
        assert!(
            matches!(error, TabularError::MalformedRow { .. }),
            "got {error:?}"
        );
    }

    #[test]
    fn top_posts_bad_url_fails_closed() {
        let text = TOP_POSTS_CSV.replace(
            "-share-7486118749298998242-8QlO",
            "-activity-7486118749298998242",
        );
        let error = parse_csv_report(ReportKind::TopPosts, &text).unwrap_err();
        assert!(
            matches!(&error, TabularError::MalformedRow { reason, .. } if reason.contains("share")),
            "got {error:?}"
        );
    }

    #[test]
    fn engagement_series_parses_daily_points() {
        let report = parse_csv_report(ReportKind::Engagement, ENGAGEMENT_CSV).unwrap();
        let LinkedInReport::Engagement(series) = report else {
            panic!("expected engagement series, got {report:?}");
        };
        assert_eq!(series.points.len(), 2);
        assert_eq!(
            series.points[0],
            DailyPoint {
                date: NaiveDate::from_ymd_opt(2025, 8, 29).unwrap(),
                impressions: 1204,
                engagements: 34,
            }
        );
        assert_eq!(series.points[1].impressions, 986);
    }

    #[test]
    fn engagement_bad_number_fails_closed() {
        let text = ENGAGEMENT_CSV.replace("1204", "1,2O4");
        let error = parse_csv_report(ReportKind::Engagement, &text).unwrap_err();
        assert!(
            matches!(error, TabularError::MalformedRow { .. }),
            "got {error:?}"
        );
    }

    #[test]
    fn engagement_blank_required_cell_fails_closed() {
        let text = ENGAGEMENT_CSV.replace("1204", "");
        let error = parse_csv_report(ReportKind::Engagement, &text).unwrap_err();
        assert!(
            matches!(&error, TabularError::MalformedRow { reason,.. } if reason.contains("impressions")),
            "got {error:?}"
        );
    }

    #[test]
    fn engagement_missing_header_fails_closed() {
        let text = "Day,Views,Reactions\n8/29/2025,1204,34\n";
        let error = parse_csv_report(ReportKind::Engagement, text).unwrap_err();
        assert!(
            matches!(error, TabularError::MissingHeader { .. }),
            "got {error:?}"
        );
    }

    #[test]
    fn followers_series_parses_total_and_points() {
        let report = parse_csv_report(ReportKind::Followers, FOLLOWERS_CSV).unwrap();
        let LinkedInReport::Followers(series) = report else {
            panic!("expected followers series, got {report:?}");
        };
        assert_eq!(series.total_followers, 1876);
        assert_eq!(series.as_of, NaiveDate::from_ymd_opt(2025, 8, 29).unwrap());
        assert_eq!(series.points.len(), 2);
        assert_eq!(series.points[1].new_followers, 5);
    }

    #[test]
    fn followers_missing_total_line_fails_closed() {
        let text = FOLLOWERS_CSV.replace("Total followers on 8/29/2025,1876\n\n", "");
        let error = parse_csv_report(ReportKind::Followers, &text).unwrap_err();
        assert!(
            matches!(error, TabularError::MissingHeader { .. }),
            "got {error:?}"
        );
    }

    #[test]
    fn followers_bad_total_count_fails_closed() {
        let text = FOLLOWERS_CSV.replace("1876", "");
        let error = parse_csv_report(ReportKind::Followers, &text).unwrap_err();
        assert!(
            matches!(error, TabularError::MalformedRow { .. }),
            "got {error:?}"
        );
    }

    #[test]
    fn discovery_summary_parses_window_and_counts() {
        let report = parse_csv_report(ReportKind::Discovery, DISCOVERY_CSV).unwrap();
        let LinkedInReport::Discovery(summary) = report else {
            panic!("expected discovery summary, got {report:?}");
        };
        assert_eq!(
            summary.window_start,
            NaiveDate::from_ymd_opt(2025, 8, 29).unwrap()
        );
        assert_eq!(
            summary.window_end,
            NaiveDate::from_ymd_opt(2026, 8, 28).unwrap()
        );
        assert_eq!(summary.impressions, 69_371);
        assert_eq!(summary.members_reached, 30_164);
    }

    #[test]
    fn discovery_missing_key_fails_closed() {
        let text = DISCOVERY_CSV.replace("Members reached,30164\n", "");
        let error = parse_csv_report(ReportKind::Discovery, &text).unwrap_err();
        assert!(
            matches!(&error, TabularError::MissingHeader { header, .. } if header.contains("Members reached")),
            "got {error:?}"
        );
    }

    #[test]
    fn discovery_bad_window_fails_closed() {
        let text = DISCOVERY_CSV.replace("8/29/2025 - 8/28/2026", "the previous 12 months");
        let error = parse_csv_report(ReportKind::Discovery, &text).unwrap_err();
        assert!(
            matches!(error, TabularError::MalformedRow { .. }),
            "got {error:?}"
        );
    }

    #[test]
    fn discovery_conflicting_duplicate_fails_closed() {
        let text = format!("{DISCOVERY_CSV}Impressions,1000\n");
        let error = parse_csv_report(ReportKind::Discovery, &text).unwrap_err();
        assert!(
            matches!(&error, TabularError::MalformedRow { reason, .. } if reason.contains("duplicate")),
            "got {error:?}"
        );
    }

    #[test]
    fn audience_demographics_parse_and_sub_bucket_convention() {
        let report =
            parse_csv_report(ReportKind::AudienceDemographics, AUDIENCE_DEMOGRAPHICS_CSV).unwrap();
        let LinkedInReport::AudienceDemographics(demographics) = report else {
            panic!("expected audience demographics, got {report:?}");
        };
        assert_eq!(
            demographics.rows,
            vec![
                DemographicRow {
                    facet: "Company".to_string(),
                    value: "Amazon".to_string(),
                    percentage: 10.5,
                },
                DemographicRow {
                    facet: "Company".to_string(),
                    value: "Microsoft Corp".to_string(),
                    percentage: 1.0,
                },
                DemographicRow {
                    facet: "Company".to_string(),
                    value: "Contoso".to_string(),
                    percentage: 0.5,
                },
                DemographicRow {
                    facet: "Job Title".to_string(),
                    value: "Software Engineer".to_string(),
                    percentage: 25.0,
                },
            ]
        );
    }

    #[test]
    fn content_demographics_parse_direct_rows() {
        let report =
            parse_csv_report(ReportKind::ContentDemographics, CONTENT_DEMOGRAPHICS_CSV).unwrap();
        let LinkedInReport::ContentDemographics(demographics) = report else {
            panic!("expected content demographics, got {report:?}");
        };
        assert_eq!(demographics.rows.len(), 2);
        assert_eq!(demographics.rows[0].facet, "Company");
        assert_eq!(demographics.rows[1].value, "United States");
        assert_eq!(demographics.rows[1].percentage, 5.0);
    }

    #[test]
    fn demographics_bad_percentage_fails_closed() {
        let text = CONTENT_DEMOGRAPHICS_CSV.replace("10.5%", "abc%");
        let error = parse_csv_report(ReportKind::ContentDemographics, &text).unwrap_err();
        assert!(
            matches!(error, TabularError::MalformedRow { .. }),
            "got {error:?}"
        );
    }

    #[test]
    fn demographics_value_before_facet_fails_closed() {
        let text = "Top Demographics,Value,Percentage\nAmazon,10.5%\nCompany,\nAmazon,10.5%\n";
        let error = parse_csv_report(ReportKind::AudienceDemographics, text).unwrap_err();
        assert!(
            matches!(&error, TabularError::MalformedRow { reason, .. } if reason.contains("facet")),
            "got {error:?}"
        );
    }

    #[test]
    fn empty_and_blank_input_fail_closed() {
        let kinds = [
            (
                ReportKind::AudienceDemographics,
                "audience demographics header",
            ),
            (
                ReportKind::ContentDemographics,
                "content demographics header",
            ),
            (ReportKind::Discovery, "discovery keys"),
            (ReportKind::Engagement, "engagement header"),
            (ReportKind::Followers, "followers total"),
            (ReportKind::TopPosts, "top posts header"),
        ];
        for (kind, label) in kinds {
            for empty in ["", "\n\n  \n"] {
                let result = parse_csv_report(kind, empty);
                assert!(result.is_err(), "{label} accepted empty input {empty:?}");
            }
        }
    }

    #[test]
    fn parsing_is_deterministic() {
        let csv_kinds = [
            (ReportKind::TopPosts, TOP_POSTS_CSV),
            (ReportKind::Engagement, ENGAGEMENT_CSV),
            (ReportKind::Followers, FOLLOWERS_CSV),
            (ReportKind::Discovery, DISCOVERY_CSV),
            (ReportKind::AudienceDemographics, AUDIENCE_DEMOGRAPHICS_CSV),
            (ReportKind::ContentDemographics, CONTENT_DEMOGRAPHICS_CSV),
        ];
        for (kind, content) in csv_kinds {
            let first = parse_csv_report(kind, content).unwrap();
            let second = parse_csv_report(kind, content).unwrap();
            assert_eq!(
                first,
                second,
                "{:?} parses non-deterministically",
                kind.label()
            );
        }
    }

    #[test]
    fn parse_xlsx_rejects_non_archive_input() {
        let error = parse_xlsx(b"not an xlsx document").unwrap_err();
        assert!(matches!(error, TabularError::Workbook(_)), "got {error:?}");
    }

    #[test]
    fn parse_file_bytes_routes_csv_by_report_suffix() {
        let expected: &[(&str, (&str, &str))] = &[
            ("overall-DISCOVERY.csv", (DISCOVERY_CSV, "discovery")),
            ("daily-ENGAGEMENT.csv", (ENGAGEMENT_CSV, "engagement")),
            (
                "most recent posts-MOST RECENT POSTS.csv",
                (TOP_POSTS_CSV, "most_recent_posts"),
            ),
            ("Top posts-TOP POSTS.csv", (TOP_POSTS_CSV, "top_posts")),
            ("weekly-FOLLOWERS.csv", (FOLLOWERS_CSV, "followers")),
            (
                "audience demographics-AUDIENCE DEMOGRAPHICS.csv",
                (AUDIENCE_DEMOGRAPHICS_CSV, "audience_demographics"),
            ),
            (
                "content demographics-CONTENT DEMOGRAPHICS.csv",
                (CONTENT_DEMOGRAPHICS_CSV, "content_demographics"),
            ),
        ];
        for (name, (content, tag)) in expected {
            let reports = parse_file_bytes(name, content.as_bytes()).unwrap();
            assert_eq!(reports.len(), 1, "file {name:?} produced {reports:?}");
            let json = serde_json::to_value(&reports[0]).unwrap();
            assert_eq!(
                json.get("report").and_then(serde_json::Value::as_str),
                Some(*tag),
                "file {name:?} routed to the wrong report kind"
            );
        }
    }

    #[test]
    fn parse_file_bytes_fails_closed_on_unknown_suffix_and_extension() {
        let unsupported = parse_file_bytes("notes-METRICS.csv", b"any,thing");
        assert!(
            matches!(unsupported, Err(TabularError::UnsupportedReport(ref token)) if token.as_str() == "METRICS"),
            "got {unsupported:?}"
        );
        let no_dash = parse_file_bytes("ENGAGEMENT.csv", ENGAGEMENT_CSV.as_bytes());
        assert!(
            matches!(no_dash, Err(TabularError::UnsupportedReport(_))),
            "got {no_dash:?}"
        );
        let unknown = parse_file_bytes("export.tsv", b"anything");
        assert!(
            matches!(unknown, Err(TabularError::UnknownExtension(ref name)) if name.as_str() == "export.tsv"),
            "got {unknown:?}"
        );
        let no_extension = parse_file_bytes("export", b"anything");
        assert!(
            matches!(no_extension, Err(TabularError::UnknownExtension(_))),
            "got {no_extension:?}"
        );
    }

    #[test]
    fn parse_file_bytes_rejects_non_utf8_csv() {
        let invalid: Vec<u8> = {
            let mut bytes = ENGAGEMENT_CSV.as_bytes().to_vec();
            bytes[6] = 0xC3; // split a UTF-8 codepoint inside the fixture
            bytes
        };
        let error = parse_file_bytes("daily-ENGAGEMENT.csv", &invalid).unwrap_err();
        assert!(
            matches!(error, TabularError::InvalidEncoding(_)),
            "got {error:?}"
        );
    }

    #[test]
    fn post_identity_extracts_id_and_slugs() {
        let url = "https://www.linkedin.com/posts/raliane_dataengineering-softwarearchitecture-systemsthinking-share-7486118749298998242-8QlO";
        assert_eq!(
            extract_post_identity(url).unwrap(),
            (
                "7486118749298998242".to_string(),
                vec![
                    "dataengineering".to_string(),
                    "softwarearchitecture".to_string(),
                    "systemsthinking".to_string(),
                ]
            )
        );
        assert_eq!(
            extract_post_identity(&format!("{url}?trk=feed")).unwrap().0,
            "7486118749298998242"
        );
        assert_eq!(
            extract_post_identity(&format!("{url}#comment-1"))
                .unwrap()
                .0,
            "7486118749298998242"
        );
        let (id, slugs) = extract_post_identity(
            "https://www.linkedin.com/posts/raliane_systemsthinking-share-42-aQlO",
        )
        .unwrap();
        assert_eq!(id, "42");
        assert_eq!(slugs, vec!["systemsthinking".to_string()]);
    }

    #[test]
    fn post_identity_rejects_non_share_permalinks() {
        assert!(extract_post_identity(
            "https://www.linkedin.com/posts/raliane_systemsthinking-activity-7400000000000000000-aQlO"
        )
        .is_err());
        assert!(extract_post_identity("https://www.linkedin.com/feed/update/").is_err());
        assert!(
            extract_post_identity(
                "https://www.linkedin.com/posts/raliane_systemsthinking-share-late-8QlO"
            )
            .is_err()
        );
    }

    #[test]
    fn mdy_dates_and_counts_parse() {
        assert_eq!(parse_mdy("8/29/2025"), NaiveDate::from_ymd_opt(2025, 8, 29));
        assert_eq!(
            parse_mdy("08/29/2025"),
            NaiveDate::from_ymd_opt(2025, 8, 29)
        );
        assert_eq!(parse_mdy("2025-08-29"), None);
        assert!(parse_mdy("2/30/2025").is_none());
        assert_eq!(parse_u64("69,371"), Some(69_371));
        assert_eq!(parse_u64("-3"), None);
        assert_eq!(parse_u64(""), None);
    }

    #[test]
    fn percentage_conventions_are_deterministic() {
        assert_eq!(parse_percentage("1%").unwrap(), 1.0);
        assert_eq!(parse_percentage("< 1%").unwrap(), 0.5);
        assert_eq!(parse_percentage("<1%").unwrap(), 0.5);
        assert_eq!(parse_percentage("12.5%").unwrap(), 12.5);
        assert_eq!(parse_percentage("87").unwrap(), 87.0);
        for invalid in ["", "%", "abc%", "-3%", "nan", "inf"] {
            assert!(
                parse_percentage(invalid).is_err(),
                "{invalid:?} was accepted"
            );
        }
    }

    // ------------------------------------------------------------------
    // Ingestion budgets (M7): typed refusals, hermetic through a minimal
    // in-memory XLSX builder (no fixture files).
    // ------------------------------------------------------------------

    /// 1-based column index (1 = `A`) as spreadsheet letters (78 = `CZ`).
    fn column_name(index: usize) -> String {
        let mut index = index;
        let mut letters = String::new();
        while index > 0 {
            index -= 1;
            letters.insert(0, char::from(b'A' + (index % 26) as u8));
            index /= 26;
        }
        letters
    }

    /// One worksheet body: an optional declared `<dimension>` tag plus
    /// row-major inline-string cells (an empty row yields a blank `<row/>`,
    /// and inline strings need no shared-strings part).
    fn worksheet_xml(dimension: Option<&str>, rows: &[&[&str]]) -> String {
        let mut xml = String::from(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">"#,
        );
        if let Some(dimension) = dimension {
            xml.push_str(&format!(r#"<dimension ref="{dimension}"/>"#));
        }
        xml.push_str("<sheetData>");
        for (row_index, row) in rows.iter().enumerate() {
            let row_number = row_index + 1;
            if row.is_empty() {
                xml.push_str(&format!(r#"<row r="{row_number}"/>"#));
                continue;
            }
            xml.push_str(&format!(r#"<row r="{row_number}">"#));
            for (column_index, value) in row.iter().enumerate() {
                xml.push_str(&format!(
                    r#"<c r="{}{row_number}" t="inlineStr"><is><t>{value}</t></is></c>"#,
                    column_name(column_index + 1),
                ));
            }
            xml.push_str("</row>");
        }
        xml.push_str("</sheetData></worksheet>");
        xml
    }

    /// Worksheet XML with the `<dimension>` tag auto-derived from the row
    /// shape (`A1:<last column><last row>`).
    fn sheet_body(rows: &[&[&str]]) -> String {
        let width = rows.iter().map(|row| row.len()).max().unwrap_or(1);
        worksheet_xml(
            Some(&format!("A1:{}{}", column_name(width), rows.len())),
            rows,
        )
    }

    /// Assemble the minimal workbook parts (content types, rels, workbook,
    /// per-sheet worksheets) into `.xlsx` bytes.
    fn workbook_bytes(sheets: &[(&str, String)]) -> Vec<u8> {
        use std::io::Write as _;

        let mut cursor = std::io::Cursor::new(Vec::<u8>::new());
        let mut archive = zip::ZipWriter::new(&mut cursor);
        let options = || {
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
        };

        let mut content_types = String::from(
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
        );
        content_types.push_str(
            r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>"#,
        );
        content_types.push_str(r#"<Default Extension="xml" ContentType="application/xml"/>"#);
        content_types.push_str(
            r#"<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>"#,
        );
        for (sheet_number, _) in sheets.iter().enumerate() {
            content_types.push_str(&format!(
                r#"<Override PartName="/xl/worksheets/sheet{}.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#,
                sheet_number + 1
            ));
        }
        content_types.push_str("</Types>");
        archive
            .start_file("[Content_Types].xml", options())
            .unwrap();
        archive.write_all(content_types.as_bytes()).unwrap();

        archive.start_file("_rels/.rels", options()).unwrap();
        archive
            .write_all(
                br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            )
            .unwrap();

        let mut workbook = String::from(
            r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>"#,
        );
        let mut workbook_rels = String::from(
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
        );
        for (sheet_number, (name, _)) in sheets.iter().enumerate() {
            workbook.push_str(&format!(
                r#"<sheet name="{name}" sheetId="{}" r:id="rId{}"/>"#,
                sheet_number + 1,
                sheet_number + 1
            ));
            workbook_rels.push_str(&format!(
                r#"<Relationship Id="rId{}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet{}.xml"/>"#,
                sheet_number + 1,
                sheet_number + 1
            ));
        }
        workbook.push_str("</sheets></workbook>");
        workbook_rels.push_str("</Relationships>");
        archive.start_file("xl/workbook.xml", options()).unwrap();
        archive.write_all(workbook.as_bytes()).unwrap();
        archive
            .start_file("xl/_rels/workbook.xml.rels", options())
            .unwrap();
        archive.write_all(workbook_rels.as_bytes()).unwrap();
        for (sheet_number, (_, body)) in sheets.iter().enumerate() {
            archive
                .start_file(
                    format!("xl/worksheets/sheet{}.xml", sheet_number + 1),
                    options(),
                )
                .unwrap();
            archive.write_all(body.as_bytes()).unwrap();
        }
        archive.finish().unwrap();
        cursor.into_inner()
    }

    #[test]
    fn csv_cell_budget_refuses_with_report_identity() {
        let limits = Limits {
            cells_per_export: 8,
            ..Limits::global()
        };
        let error = parse_csv_report_with_limits(ReportKind::Engagement, ENGAGEMENT_CSV, &limits)
            .unwrap_err();
        assert!(
            matches!(
                &error,
                TabularError::CellBudgetExceeded { path_or_sheet, count }
                    if path_or_sheet == "engagement" && *count == 9
            ),
            "got {error:?}"
        );
        // The refusal names the refused count and the documented budget.
        assert!(
            error
                .to_string()
                .contains("cell/row budget exceeded in engagement: 9"),
            "display: {error}"
        );

        // The same export at exactly its budget parses (budgets are
        // inclusive maxima).
        let limits = Limits {
            cells_per_export: 9,
            ..Limits::global()
        };
        assert!(
            parse_csv_report_with_limits(ReportKind::Engagement, ENGAGEMENT_CSV, &limits).is_ok()
        );
    }

    #[test]
    fn csv_row_budget_refuses_with_report_identity() {
        let limits = Limits {
            rows_per_sheet: 2,
            ..Limits::global()
        };
        let error = parse_csv_report_with_limits(ReportKind::Engagement, ENGAGEMENT_CSV, &limits)
            .unwrap_err();
        assert!(
            matches!(
                &error,
                TabularError::CellBudgetExceeded { path_or_sheet, count }
                    if path_or_sheet == "engagement" && *count == 3
            ),
            "got {error:?}"
        );

        // A zero budget refuses every non-empty export.
        let limits = Limits {
            rows_per_sheet: 0,
            ..Limits::global()
        };
        let error = parse_csv_report_with_limits(ReportKind::Engagement, ENGAGEMENT_CSV, &limits)
            .unwrap_err();
        assert!(
            matches!(&error, TabularError::CellBudgetExceeded { count: 1, .. }),
            "got {error:?}"
        );
    }

    #[test]
    fn csv_budget_is_on_cells_not_cell_length() {
        // A single one-megabyte cell value stays acceptable under the default
        // limits by design: provenance must carry the value verbatim, so the
        // budget bounds the total cell count, not any single cell's length.
        let padded_value = "x".repeat(1 << 20);
        let text = format!("Top Demographics,Value,Percentage\nCompany,{padded_value},10.5%\n");
        let report = parse_csv_report(ReportKind::ContentDemographics, &text).unwrap();
        let LinkedInReport::ContentDemographics(demographics) = report else {
            panic!("expected content demographics");
        };
        assert_eq!(demographics.rows[0].value, padded_value);
    }

    #[test]
    fn csv_budget_refuses_over_the_default_cap_and_names_its_identity() {
        // MAX_CELL_COUNT + 1 fields in a single padded row: the running cell
        // count refuses during materialization (before any report parse).
        let mut fields = String::with_capacity(2 * MAX_CELL_COUNT + 1);
        for index in 0..=MAX_CELL_COUNT {
            if index > 0 {
                fields.push(',');
            }
            fields.push('1');
        }
        let error = parse_csv_report(ReportKind::Engagement, &fields).unwrap_err();
        assert!(
            matches!(
                &error,
                TabularError::CellBudgetExceeded { path_or_sheet, count }
                    if path_or_sheet == "engagement" && *count == MAX_CELL_COUNT + 1
            ),
            "got {error:?}"
        );

        // File-routed exports name the file as the budget identity.
        let error = parse_file_bytes("daily-ENGAGEMENT.csv", fields.as_bytes()).unwrap_err();
        assert!(
            matches!(
                &error,
                TabularError::CellBudgetExceeded { path_or_sheet, .. }
                    if path_or_sheet == "daily-ENGAGEMENT.csv"
            ),
            "got {error:?}"
        );
    }

    #[test]
    fn xlsx_happy_path_streams_sheets_into_the_same_reports() {
        let bytes = workbook_bytes(&[(
            "ENGAGEMENT",
            sheet_body(&[
                &["Date", "Impressions", "Engagements"],
                &["8/29/2025", "1204", "34"],
                &["8/30/2025", "986", "21"],
            ]),
        )]);
        let reports = parse_xlsx(&bytes).unwrap();
        let expected = vec![parse_csv_report(ReportKind::Engagement, ENGAGEMENT_CSV).unwrap()];
        assert_eq!(reports, expected);

        // Blank leading rows anchor the dense grid at the first non-empty
        // cell, exactly like the CSV materialization.
        let anchored = workbook_bytes(&[(
            "ENGAGEMENT",
            sheet_body(&[
                &[],
                &["Date", "Impressions", "Engagements"],
                &["8/29/2025", "1204", "34"],
                &["8/30/2025", "986", "21"],
            ]),
        )]);
        assert_eq!(parse_xlsx(&anchored).unwrap(), expected);
    }

    #[test]
    fn xlsx_declared_row_dimension_refuses_before_streaming() {
        // 250,000 declared rows exceed MAX_ROWS_PER_SHEET before any cell is
        // streamed.
        let body = worksheet_xml(
            Some("A1:C250000"),
            &[&["Date", "Impressions", "Engagements"]],
        );
        let bytes = workbook_bytes(&[("ENGAGEMENT", body)]);
        let error = parse_xlsx(&bytes).unwrap_err();
        assert!(
            matches!(
                &error,
                TabularError::CellBudgetExceeded { path_or_sheet, count }
                    if path_or_sheet == "ENGAGEMENT" && *count == 250_000
            ),
            "got {error:?}"
        );
    }

    #[test]
    fn xlsx_declared_cell_dimension_refuses_before_streaming() {
        // 200,000 rows × 52 columns = 10,400,000 declared cells: inside the
        // row cap, past the cell budget — refused before the stream.
        let body = worksheet_xml(
            Some("A1:AZ200000"),
            &[&["Date", "Impressions", "Engagements"]],
        );
        let bytes = workbook_bytes(&[("ENGAGEMENT", body)]);
        let error = parse_xlsx(&bytes).unwrap_err();
        assert!(
            matches!(
                &error,
                TabularError::CellBudgetExceeded { path_or_sheet, count }
                    if path_or_sheet == "ENGAGEMENT" && *count == 200_000 * 52
            ),
            "got {error:?}"
        );
    }

    #[test]
    fn xlsx_stream_count_refuses_when_the_declared_area_lies() {
        // No <dimension> tag (the declared area defaults to a single cell)
        // and a small cell budget: the exact streamed span must still refuse
        // mid-materialization.
        let body = worksheet_xml(
            None,
            &[
                &["Date", "Impressions", "Engagements"],
                &["8/29/2025", "1204", "34"],
            ],
        );
        let bytes = workbook_bytes(&[("ENGAGEMENT", body)]);
        let limits = Limits {
            cells_per_export: 3,
            ..Limits::global()
        };
        let error = parse_xlsx_with_limits(&bytes, &limits).unwrap_err();
        // Row 1 projects 1×3=3 (within budget); row 2 projects 2×3=6.
        assert!(
            matches!(
                &error,
                TabularError::CellBudgetExceeded { path_or_sheet, count }
                    if path_or_sheet == "ENGAGEMENT" && *count == 6
            ),
            "got {error:?}"
        );
    }

    #[test]
    fn xlsx_workbook_budget_spans_sheets() {
        // The DISCOVERY sheet consumes 3×2=6 cells of an 8-cell budget; the
        // second sheet's declared 3×3=9-cell area then exceeds the remainder
        // and is refused by its sheet name.
        let discovery = sheet_body(&[
            &["Overall Performance", "8/29/2025 - 8/28/2026"],
            &["Impressions", "69371"],
            &["Members reached", "30164"],
        ]);
        let engagement = sheet_body(&[
            &["Date", "Impressions", "Engagements"],
            &["8/29/2025", "1204", "34"],
            &["8/30/2025", "986", "21"],
        ]);
        let bytes = workbook_bytes(&[("DISCOVERY", discovery), ("ENGAGEMENT", engagement)]);
        let limits = Limits {
            cells_per_export: 8,
            ..Limits::global()
        };
        let error = parse_xlsx_with_limits(&bytes, &limits).unwrap_err();
        assert!(
            matches!(
                &error,
                TabularError::CellBudgetExceeded { path_or_sheet, count }
                    if path_or_sheet == "ENGAGEMENT" && *count == 9
            ),
            "got {error:?}"
        );
    }

    #[test]
    fn xlsx_empty_sheet_still_fails_closed() {
        let bytes = workbook_bytes(&[("ENGAGEMENT", worksheet_xml(None, &[]))]);
        let error = parse_xlsx(&bytes).unwrap_err();
        assert!(
            matches!(error, TabularError::MissingHeader { .. }),
            "got {error:?}"
        );
    }

    proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(256))]

        #[test]
        fn percentage_roundtrips(
            value in 0.0f64..=100.0,
            with_percent in proptest::bool::ANY,
        ) {
            let text = if with_percent {
                format!("{value}%")
            } else {
                format!("{value}")
            };
            assert_eq!(parse_percentage(&text).unwrap(), value, "input {text:?}");
        }

        #[test]
        fn share_url_yields_extracted_post_id(
            id_value in any::<u64>(),
            zero_padded in proptest::bool::ANY,
            code in proptest::string::string_regex("[A-Za-z0-9]{1,8}").unwrap(),
        ) {
            let digits = if zero_padded {
                format!("00{id_value}")
            } else {
                id_value.to_string()
            };
            let url = format!(
                "https://www.linkedin.com/posts/raliane_dataengineering-softwarearchitecture-systemsthinking-share-{digits}-{code}"
            );
            let row = format!("{url},8/29/2025,34,,,{url},8/29/2025,1204");
            let csv = format!(
                "Maximum of 50 posts per group.\n\n\
                 Post URL,Post Publish Date,Engagements,,,Post URL,Post Publish Date,Impressions\n\
                 {row}\n\n"
            );
            let report = parse_csv_report(ReportKind::TopPosts, &csv)
                .unwrap_or_else(|error| panic!("property url {url:?} failed to parse: {error:?}"));
            let LinkedInReport::TopPosts(top) = report else {
                panic!("expected top posts, got {report:?}");
            };
            prop_assert_eq!(top.by_engagements.len(), 1);
            prop_assert_eq!(top.by_impressions.len(), 1);
            prop_assert_eq!(top.by_engagements[0].post_id.as_str(), digits.as_str());
            prop_assert_eq!(top.by_impressions[0].post_id.as_str(), digits.as_str());
            assert!(
                top.by_engagements[0].topic_slugs
                    == vec!["dataengineering", "softwarearchitecture", "systemsthinking"],
                "slugs for {url:?}"
            );
        }
    }
}
