//! Live ad-library scraping adapters.
//!
//! One adapter per supported public ad library (LinkedIn Ad Library, Meta
//! Ad Library, Google Ads Transparency Center), all sharing the same
//! fail-closed pipeline:
//!
//! 1. **Validate** — a constructed [`SponsoredQuery`] is the only route in;
//!    the type cannot round-trip an unvalidated shape.
//! 2. **Rate limit** — every scrape acquires one slot from a
//!    [`daf_resilience::LeakyBucket`] (burst 1, one slot per 1000 ms). The
//!    budget is enforced PER LIBRARY and shared: every scraper a
//!    [`DefaultScraperFactory`] mints holds the factory's one budget for
//!    that library (and default factories share one process-wide registry),
//!    so minting scrapers cannot mint fresh allowances. A drained bucket
//!    refuses loudly with [`AdsError::RateLimitExceeded`]; the code never
//!    sleeps or spins.
//! 3. **Fetch** — the page source string comes from the browser stack
//!    (`theligi-browser::BrowserProvider::open`); this adapter is Rust-native
//!    transport consumption only and mutates no store.
//! 4. **Fail closed** — login-wall markers yield [`AdsError::LoginWallDetected`]
//!    and never a fabricated payload; an unrecognized page shape (e.g. a
//!    results-area SPA shell with no rendered text) yields
//!    [`AdsError::PageShapeUnknown`]. A recognized shape with zero rendered
//!    cards is an honest empty [`Vec`]. The wall/shape decision is
//!    deterministic and documented exactly in `LibraryScraper::scrape`:
//!    shape markers are evaluated first, and wall wording that appears only
//!    inside a card's own text is ad copy, not a wall.
//! 5. **Extract** — deterministic text heuristics over the parsed document
//!    (`theligi-document::DocumentParser`): `Sponsored`/`Promoted` trigger
//!    lines, org-like advertiser lines around them, whole-line media-format
//!    markers, and the first external link as the candidate landing page.
//! 6. **Provenance first** — the page source is hashed with BLAKE3
//!    (`blake3::hash(...).to_hex()`) and stamped into
//!    [`AdsProvenance::now`] alongside acquisition method, parser version and
//!    extraction rule version; records carry the same
//!    [`AdRecord::raw_content_hash`]. Ingest rides a typed
//!    [`theligi_message::MessageEnvelope`] and never mutates
//!    Oxigraph or HelixDB directly.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use daf_resilience::{BucketConfig, BucketError, Clock, LeakyBucket, MonotonicClock};
use serde::{Deserialize, Serialize};
use theligi_browser::{BrowserError, BrowserProvider};
use theligi_core::SchemaVersion;
use theligi_document::{Document, DocumentError, DocumentParser, Result as DocumentResult};
use theligi_message::{CausationId, CorrelationId, MessageEnvelope};
use thiserror::Error;

/// Provenance `acquisition_method` stamped on every scraped page.
pub const ACQUISITION_METHOD: &str = "browser_scrape";

/// Version of the deterministic ad-card extraction heuristics shipped here.
pub const EXTRACTION_RULE_VERSION: &str = "ad-library-scrape-v1";

/// Schema version of the [`AdsIngestMessage`] payload.
const INGEST_SCHEMA_VERSION: &str = "1";

/// Leaky-bucket policy: burst 1, one slot refilled per 1000 ms (~1 req/s).
const RATE_CAPACITY: u64 = 1;
const RATE_LEAK_MS_PER_TOKEN: u64 = 1000;

/// The public ad libraries this adapter scrapes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdLibrary {
    /// LinkedIn Ad Library (`linkedin.com/ad-library`).
    LinkedInAdLibrary,
    /// Meta Ad Library (`facebook.com/ads/library`).
    MetaAdLibrary,
    /// Google Ads Transparency Center (`adstransparency.google.com`).
    GoogleAdsTransparency,
}

impl fmt::Display for AdLibrary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LinkedInAdLibrary => write!(f, "linkedin-ad-library"),
            Self::MetaAdLibrary => write!(f, "meta-ad-library"),
            Self::GoogleAdsTransparency => write!(f, "google-ads-transparency"),
        }
    }
}

/// The rendered media format of a scraped ad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdFormat {
    /// A video ad.
    Video,
    /// A single-image (or photo) ad.
    Image,
    /// A multi-frame carousel ad.
    Carousel,
    /// A plain-text ad with no media card.
    Text,
    /// Several distinct media markers were found in the card window.
    Mixed,
    /// No format marker was found; the format is honestly unknown.
    Unknown,
}

/// A validated sponsored-ad search: keyword + region + active-only filter.
///
/// Construction is the only route in: [`SponsoredQuery::new`] validates and
/// every consumer reads through the accessors. `Deserialize` is deliberately
/// not derived so an unvalidated shape cannot be smuggled in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SponsoredQuery {
    keyword: String,
    region: String,
    active_only: bool,
}

impl SponsoredQuery {
    /// Build a validated query.
    ///
    /// The keyword must be non-empty. The region must be 2..=6 characters of
    /// uppercase ASCII letters/digits (ISO-3166 alpha-2 like `US`/`IE`, or
    /// the libraries' region-style codes like `IE2421`); a dash-suffixed
    /// form (`IE-NM`) is *not* accepted by the `A-Z`/`0-9` charset pinned for
    /// URL assembly.
    ///
    /// # Errors
    /// [`AdsError::InvalidQuery`] naming the offending field.
    pub fn new(
        keyword: impl Into<String>,
        region: impl Into<String>,
        active_only: bool,
    ) -> Result<Self, AdsError> {
        let keyword = keyword.into();
        let region = region.into();
        if keyword.trim().is_empty() {
            return Err(AdsError::InvalidQuery(
                "keyword must not be empty".to_string(),
            ));
        }
        let region_ok_len = (2..=6).contains(&region.len());
        let region_ok_chars = region
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
        if !region_ok_len || !region_ok_chars {
            return Err(AdsError::InvalidQuery(format!(
                "region {region:?}: expected 2..=6 characters of A-Z/0-9 (e.g. US, IE)"
            )));
        }
        Ok(Self {
            keyword,
            region,
            active_only,
        })
    }

    /// The free-text keyword searched for.
    pub fn keyword(&self) -> &str {
        &self.keyword
    }

    /// The validated region code.
    pub fn region(&self) -> &str {
        &self.region
    }

    /// Whether the search restricted to currently-active ads.
    pub fn active_only(&self) -> bool {
        self.active_only
    }
}

/// One ad record extracted from a scraped library page.
///
/// `first_seen`/`last_seen` are left `None` unless the page exposes them;
/// the adapter never fabricates observation times. `raw_content_hash` is the
/// BLAKE3 hex of the exact page-source slice the extraction consumed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdRecord {
    /// The library the ad was observed in.
    pub library: AdLibrary,
    /// The advertiser name extracted from the card.
    pub advertiser: String,
    /// The rendered media format marker extracted from the card.
    pub ad_format: AdFormat,
    /// Topic tokens: the search keyword's tokens corroborated by the card
    /// window, falling back to the advertiser's own tokens.
    pub topic_keywords: Vec<String>,
    /// Candidate landing page: the first external link on the page
    /// (percent-decoded; wrapper links unwrapped). `None` when the page
    /// exposes no external link.
    pub landing_url: Option<String>,
    /// First-observable date if the page exposes one.
    pub first_seen: Option<String>,
    /// Last-observable date if the page exposes one.
    pub last_seen: Option<String>,
    /// The region(s) attested by this scrape (currently the searched region).
    pub regions: Vec<String>,
    /// BLAKE3 hex of the page source the extraction consumed.
    pub raw_content_hash: String,
}

/// Provenance for one scraped page (mandatory on every ingest message).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdsProvenance {
    /// The exact URL that was opened.
    pub url: String,
    /// Retrieved-at wall-clock time in Unix millis (never zero).
    pub retrieved_at_ms: i64,
    /// BLAKE3 hex of the page source the extraction consumed.
    pub content_hash: String,
    /// Always [`ACQUISITION_METHOD`] (`browser_scrape`).
    pub acquisition_method: String,
    /// The adapter crate version (`env!("CARGO_PKG_VERSION")`).
    pub parser_version: String,
    /// Always [`EXTRACTION_RULE_VERSION`] (`ad-library-scrape-v1`).
    pub extraction_rule_version: String,
    /// The library that served the page.
    pub library: AdLibrary,
}

impl AdsProvenance {
    /// Stamp provenance for a page retrieved *now* (wall clock, UTC millis).
    pub fn now(
        library: AdLibrary,
        url: impl Into<String>,
        content_hash: impl Into<String>,
    ) -> Self {
        Self {
            url: url.into(),
            retrieved_at_ms: chrono::Utc::now().timestamp_millis(),
            content_hash: content_hash.into(),
            acquisition_method: ACQUISITION_METHOD.to_string(),
            parser_version: env!("CARGO_PKG_VERSION").to_string(),
            extraction_rule_version: EXTRACTION_RULE_VERSION.to_string(),
            library,
        }
    }
}

/// Typed ingest payload: the records scraped from one page plus that page's
/// provenance. Wrap with [`AdsIngestMessage::into_envelope`] for the message
/// pipeline; this adapter never mutates stores directly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdsIngestMessage {
    /// The ad records extracted from the page.
    pub records: Vec<AdRecord>,
    /// The page's provenance.
    pub provenance: AdsProvenance,
}

impl AdsIngestMessage {
    /// Build an ingest message from a scrape's records and provenance.
    pub fn new(records: Vec<AdRecord>, provenance: AdsProvenance) -> Self {
        Self {
            records,
            provenance,
        }
    }

    /// Wrap into a [`MessageEnvelope`] with schema version `1` and a fresh
    /// [`CorrelationId`]/[`CausationId`] pair.
    pub fn into_envelope(self) -> MessageEnvelope<Self> {
        MessageEnvelope::new(
            CorrelationId::new(),
            CausationId::new(),
            SchemaVersion::new(INGEST_SCHEMA_VERSION),
            self,
        )
    }
}

/// Typed errors for the ad-library pipeline.
#[derive(Debug, Error)]
pub enum AdsError {
    /// The library served a login wall; scraping stops (never circumvented).
    #[error("login wall detected on {library}: scraping stops, never circumvented")]
    LoginWallDetected {
        /// The library whose page was walled.
        library: AdLibrary,
    },
    /// The page shape could not be recognized (e.g. a bare SPA shell);
    /// extraction fails closed instead of guessing.
    #[error("page shape unknown for {library}: extraction refuses to guess")]
    PageShapeUnknown {
        /// The library whose page could not be recognized.
        library: AdLibrary,
    },
    /// The per-library rate budget is drained; retry later, never
    /// sleep-spin.
    #[error("rate limit exceeded: the per-library rate budget is drained; retry later")]
    RateLimitExceeded,
    /// The rate limiter itself is misconfigured — an acquire could never fit
    /// the bucket capacity. This is never a rate-limit decision: fix the
    /// policy instead of retrying.
    #[error("rate limiter misconfigured: {0}")]
    RateLimiterMisconfigured(String),
    /// The browser stack failed.
    #[error("browser error: {0}")]
    Browser(#[from] BrowserError),
    /// The document parser failed.
    #[error("document parse error: {0}")]
    Document(#[from] DocumentError),
    /// The scrape query failed validation.
    #[error("invalid scrape query: {0}")]
    InvalidQuery(String),
    /// A transport-level HTTP failure surfaced by the adapter boundary.
    #[error("http error: {0}")]
    Http(String),
}

/// The rate limiter: one [`daf_resilience::LeakyBucket`] with the published
/// DAF API — burst 1, one slot per 1000 ms (~1 request/second).
///
/// A limiter value IS one budget; its scope is decided by whoever owns it.
/// Direct scraper construction gives a scraper its own budget;
/// [`DefaultScraperFactory`] shares ONE [`ScrapeRateLimiter`] per
/// [`AdLibrary`] across every scraper it mints (process-wide for default
/// factories), so per-library limiting cannot be defeated by holding
/// several scraper values.
///
/// Acquisition is synchronous (`try_acquire`), never sleeps, and a drained
/// budget is a typed [`AdsError::RateLimitExceeded`].
pub struct ScrapeRateLimiter {
    bucket: Mutex<LeakyBucket>,
}

impl ScrapeRateLimiter {
    /// Build the default live limiter over a fresh [`MonotonicClock`].
    ///
    /// # Errors
    /// [`AdsError::InvalidQuery`] if the fixed policy were rejected (it
    /// cannot be, but the constructor stays fail-closed).
    pub fn new() -> Result<Self, AdsError> {
        Self::with_clock(Arc::new(MonotonicClock::new()))
    }

    /// Build the same policy over an explicitly injected clock
    /// (`daf_resilience::Clock`).
    ///
    /// Test/production-diagnostic injection kept available for tests and
    /// diagnostics; production binaries MUST use [`MonotonicClock`] (via
    /// [`ScrapeRateLimiter::new`]).
    ///
    /// # Errors
    /// [`AdsError::InvalidQuery`] if the policy is rejected.
    #[doc(hidden)]
    pub fn with_clock(clock: Arc<dyn Clock>) -> Result<Self, AdsError> {
        let bucket = LeakyBucket::new(
            BucketConfig {
                capacity: RATE_CAPACITY,
                leak_ms_per_token: RATE_LEAK_MS_PER_TOKEN,
            },
            clock,
        )
        .map_err(|e| AdsError::InvalidQuery(format!("rate limiter policy rejected: {e}")))?;
        Ok(Self {
            bucket: Mutex::new(bucket),
        })
    }

    /// Try to acquire one request slot. Granted → `Ok(())`; drained →
    /// [`AdsError::RateLimitExceeded`] with nothing consumed. Never sleeps
    /// (the caller's "wait" is a refusal, not a spin).
    ///
    /// A poisoned lock is RECOVERED (deterministic): the bucket state is
    /// intact — the mutex only guards an interrupted update — so the
    /// recovered level keeps enforcing the same budget. Recovery is never
    /// silent: it emits a `tracing::warn!`.
    ///
    /// # Errors
    /// [`AdsError::RateLimitExceeded`] when the budget is drained;
    /// [`AdsError::RateLimiterMisconfigured`] when an acquire could never
    /// fit the bucket capacity (a loud misconfiguration, not a rate-limit
    /// decision).
    pub fn try_acquire(&self) -> Result<(), AdsError> {
        let mut bucket = match self.bucket.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                tracing::warn!("rate limiter lock poisoned; recovering the intact bucket state");
                poisoned.into_inner()
            }
        };
        match bucket.try_acquire() {
            Ok(true) => Ok(()),
            Ok(false) => Err(AdsError::RateLimitExceeded),
            Err(BucketError::BucketOverflow { weight, capacity }) => {
                Err(AdsError::RateLimiterMisconfigured(format!(
                    "acquire of {weight} tokens exceeds the bucket capacity {capacity}"
                )))
            }
        }
    }
}

/// The scraper contract every library adapter implements.
///
/// `#[async_trait(?Send)]`: the futures are deliberately `!Send` because the
/// transport is `&dyn BrowserProvider`, and `theligi-browser`'s trait carries
/// no `Send`/`Sync` supertraits — an async move holding that reference across
/// an await cannot be a `Send`-boxed future. Scraped work therefore stays on
/// the owning task; the scraper *values* themselves remain `Send + Sync`.
#[async_trait::async_trait(?Send)]
pub trait AdLibraryScraper: Send + Sync {
    /// Build the library's search URL for a validated query
    /// (deterministic; keyword percent-encoded as a query component).
    async fn url_for(&self, query: &SponsoredQuery) -> String;

    /// Rate-limited page fetch + fail-closed extraction.
    ///
    /// # Errors
    /// [`AdsError`] — rate limit, login wall, unknown shape, browser or
    /// document transport failure.
    async fn scrape(
        &self,
        browser: &dyn BrowserProvider,
        query: &SponsoredQuery,
    ) -> Result<Vec<AdRecord>, AdsError>;
}

// ---------------------------------------------------------------------------
// Per-library metadata
// ---------------------------------------------------------------------------

/// How a page's shape is recognized: either any single marker, or a required
/// gate marker plus at least one alternate.
enum ShapeMode {
    /// Any single marker present establishes the shape.
    Any(&'static [&'static str]),
    /// All gate markers AND at least one alternate must be present. Used for
    /// SPA shells whose shell text (title) alone must NOT count as results.
    GateAndAlternates(&'static [&'static str], &'static [&'static str]),
}

/// Static per-library scraping metadata.
struct LibraryMeta {
    library: AdLibrary,
    /// Login-wall markers (lowercase). Presence is checked on the RAW page,
    /// but a wall only fires per the documented shape-first rule in
    /// `LibraryScraper::scrape`.
    login_markers: &'static [&'static str],
    /// Stable shape markers; matched against the PARSED text (scripts and
    /// style blocks stripped) so shell-only scripts cannot fake a shape.
    shape: ShapeMode,
    /// Library-internal hosts excluded from landing-link candidates.
    internal_hosts: &'static [&'static str],
    /// Whole-line card triggers (lowercase).
    card_triggers: &'static [&'static str],
}

const META_META: LibraryMeta = LibraryMeta {
    library: AdLibrary::MetaAdLibrary,
    login_markers: &["log into facebook", "log in to continue"],
    shape: ShapeMode::Any(&["ad library", "active", "sponsored"]),
    internal_hosts: &["facebook.com", "fbcdn.net"],
    card_triggers: &["sponsored"],
};

const GOOGLE_META: LibraryMeta = LibraryMeta {
    library: AdLibrary::GoogleAdsTransparency,
    login_markers: &[],
    shape: ShapeMode::GateAndAlternates(
        &["ads transparency center"],
        &["sponsored", "no results found"],
    ),
    internal_hosts: &[
        "google.com",
        "gstatic.com",
        "googleusercontent.com",
        "adstransparency",
    ],
    card_triggers: &["sponsored"],
};

const LINKEDIN_META: LibraryMeta = LibraryMeta {
    library: AdLibrary::LinkedInAdLibrary,
    login_markers: &["log in", "sign up to continue", "authwall"],
    shape: ShapeMode::Any(&["ad library"]),
    internal_hosts: &["linkedin.com", "licdn.net"],
    card_triggers: &["promoted", "sponsored"],
};

// ---------------------------------------------------------------------------
// Concrete scrapers
// ---------------------------------------------------------------------------

/// Shared engine: one library's metadata + rate limiter + document parser.
struct LibraryScraper {
    meta: &'static LibraryMeta,
    url_builder: fn(&SponsoredQuery) -> String,
    limiter: Arc<ScrapeRateLimiter>,
    parser: AdPageTextParser,
}

impl LibraryScraper {
    fn new(
        meta: &'static LibraryMeta,
        url_builder: fn(&SponsoredQuery) -> String,
    ) -> Result<Self, AdsError> {
        Self::with_limiter(meta, url_builder, Arc::new(ScrapeRateLimiter::new()?))
    }

    fn with_clock(
        meta: &'static LibraryMeta,
        url_builder: fn(&SponsoredQuery) -> String,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, AdsError> {
        Self::with_limiter(
            meta,
            url_builder,
            Arc::new(ScrapeRateLimiter::with_clock(clock)?),
        )
    }

    fn with_limiter(
        meta: &'static LibraryMeta,
        url_builder: fn(&SponsoredQuery) -> String,
        limiter: Arc<ScrapeRateLimiter>,
    ) -> Result<Self, AdsError> {
        Ok(Self {
            meta,
            url_builder,
            limiter,
            parser: AdPageTextParser,
        })
    }

    fn url(&self, query: &SponsoredQuery) -> String {
        (self.url_builder)(query)
    }

    async fn scrape(
        &self,
        browser: &dyn BrowserProvider,
        query: &SponsoredQuery,
    ) -> Result<Vec<AdRecord>, AdsError> {
        let url = self.url(query);
        // 1. Rate limit: a drained budget refuses before transport.
        self.limiter.try_acquire()?;
        // 2. Transport through the browser stack.
        let page = browser.open(url.as_str()).await?;
        // 3. Parse to text + links BEFORE the wall/shape decision: the shape
        //    markers are evaluated first (on the parsed text, so shell-only
        //    scripts and comment-hidden content cannot fake or hide a
        //    shape), and the login-wall decision then consults that parsed
        //    card shape instead of firing on raw wall-word substrings
        //    sitting in ordinary ad copy. The exact deterministic rule:
        //      * shape markers FAIL + wall markers on the raw page →
        //        [`AdsError::LoginWallDetected`] (a wall page is a wall,
        //        not merely an unknown shape);
        //      * shape markers FAIL, no wall markers →
        //        [`AdsError::PageShapeUnknown`] (honest refusal);
        //      * shape markers PASS + wall markers on the raw page →
        //        [`AdsError::LoginWallDetected`] ONLY when some marker
        //        occurrence lies OUTSIDE the extracted card windows (page
        //        chrome, navigation, redirect copy). Wall wording quoted
        //        inside an ad's own text ("log in to continue watching")
        //        is ad copy and does not refuse the page; with no marker
        //        occurrence outside the card windows, extraction proceeds.
        let document = self.parser.parse(&page).await?;
        let text_lower = document.text.to_ascii_lowercase();
        let shape_recognized = shape_present(self.meta, &text_lower);
        let wall_wording_on_raw_page = self
            .meta
            .login_markers
            .iter()
            .any(|marker| page.to_ascii_lowercase().contains(marker));
        if wall_wording_on_raw_page
            && (!shape_recognized
                || any_marker_outside_card_windows(
                    self.meta.login_markers,
                    &document.text,
                    self.meta.card_triggers,
                ))
        {
            tracing::debug!(library = %self.meta.library, url = %url, "login wall detected");
            return Err(AdsError::LoginWallDetected {
                library: self.meta.library,
            });
        }
        if !shape_recognized {
            tracing::debug!(library = %self.meta.library, url = %url, "page shape unknown");
            return Err(AdsError::PageShapeUnknown {
                library: self.meta.library,
            });
        }
        // 4. Hash the exact page source the extraction consumed.
        let content_hash = blake3::hash(page.as_bytes()).to_hex().to_string();
        // 5. Deterministic extraction over recognized shapes.
        let cards = extract_cards(&document.text, self.meta.card_triggers);
        if cards.is_empty() {
            tracing::debug!(library = %self.meta.library, url = %url, "recognized shape, zero cards");
            return Ok(Vec::new());
        }
        let page_landing = landing_link_from(&document.links, self.meta.internal_hosts);
        let records = cards
            .into_iter()
            .map(|card| {
                let topic_keywords = topic_keywords_for(query, &card.window_text, &card.advertiser);
                AdRecord {
                    library: self.meta.library,
                    advertiser: card.advertiser,
                    ad_format: card.ad_format,
                    topic_keywords,
                    landing_url: page_landing.clone(),
                    first_seen: None,
                    last_seen: None,
                    regions: vec![query.region().to_string()],
                    raw_content_hash: content_hash.clone(),
                }
            })
            .collect();
        Ok(records)
    }
}

fn shape_present(meta: &LibraryMeta, text_lower: &str) -> bool {
    match meta.shape {
        ShapeMode::Any(markers) => markers.iter().any(|marker| text_lower.contains(marker)),
        ShapeMode::GateAndAlternates(gate, alternates) => {
            gate.iter().all(|marker| text_lower.contains(marker))
                && alternates.iter().any(|marker| text_lower.contains(marker))
        }
    }
}

/// Meta Ad Library scraper (`facebook.com/ads/library`).
pub struct MetaAdLibraryScraper {
    engine: LibraryScraper,
}

impl MetaAdLibraryScraper {
    /// Build the scraper with its own ~1 request/second limiter.
    ///
    /// (A dedicated budget: only factory-minted scrapers — see
    /// [`DefaultScraperFactory`] — share the per-library budget.)
    ///
    /// # Errors
    /// [`AdsError::InvalidQuery`] if the limiter policy were rejected.
    pub fn new() -> Result<Self, AdsError> {
        Ok(Self {
            engine: LibraryScraper::new(&META_META, meta_url)?,
        })
    }

    /// Build the scraper over an explicitly injected limiter clock.
    ///
    /// Test/production-diagnostic injection; production binaries MUST use
    /// [`MonotonicClock`] (via [`MetaAdLibraryScraper::new`]).
    ///
    /// # Errors
    /// [`AdsError::InvalidQuery`] if the limiter policy is rejected.
    #[doc(hidden)]
    pub fn with_clock(clock: Arc<dyn Clock>) -> Result<Self, AdsError> {
        Ok(Self {
            engine: LibraryScraper::with_clock(&META_META, meta_url, clock)?,
        })
    }

    /// Build the scraper holding the factory's shared per-library budget.
    pub(crate) fn with_limiter(limiter: Arc<ScrapeRateLimiter>) -> Result<Self, AdsError> {
        Ok(Self {
            engine: LibraryScraper::with_limiter(&META_META, meta_url, limiter)?,
        })
    }
}

#[async_trait::async_trait(?Send)]
impl AdLibraryScraper for MetaAdLibraryScraper {
    async fn url_for(&self, query: &SponsoredQuery) -> String {
        self.engine.url(query)
    }

    async fn scrape(
        &self,
        browser: &dyn BrowserProvider,
        query: &SponsoredQuery,
    ) -> Result<Vec<AdRecord>, AdsError> {
        self.engine.scrape(browser, query).await
    }
}

/// Google Ads Transparency Center scraper.
pub struct GoogleAdsTransparencyScraper {
    engine: LibraryScraper,
}

impl GoogleAdsTransparencyScraper {
    /// Build the scraper with its own ~1 request/second limiter.
    ///
    /// (A dedicated budget: only factory-minted scrapers — see
    /// [`DefaultScraperFactory`] — share the per-library budget.)
    ///
    /// # Errors
    /// [`AdsError::InvalidQuery`] if the limiter policy were rejected.
    pub fn new() -> Result<Self, AdsError> {
        Ok(Self {
            engine: LibraryScraper::new(&GOOGLE_META, google_url)?,
        })
    }

    /// Build the scraper over an explicitly injected limiter clock.
    ///
    /// Test/production-diagnostic injection; production binaries MUST use
    /// [`MonotonicClock`] (via [`GoogleAdsTransparencyScraper::new`]).
    ///
    /// # Errors
    /// [`AdsError::InvalidQuery`] if the limiter policy is rejected.
    #[doc(hidden)]
    pub fn with_clock(clock: Arc<dyn Clock>) -> Result<Self, AdsError> {
        Ok(Self {
            engine: LibraryScraper::with_clock(&GOOGLE_META, google_url, clock)?,
        })
    }

    /// Build the scraper holding the factory's shared per-library budget.
    pub(crate) fn with_limiter(limiter: Arc<ScrapeRateLimiter>) -> Result<Self, AdsError> {
        Ok(Self {
            engine: LibraryScraper::with_limiter(&GOOGLE_META, google_url, limiter)?,
        })
    }
}

#[async_trait::async_trait(?Send)]
impl AdLibraryScraper for GoogleAdsTransparencyScraper {
    async fn url_for(&self, query: &SponsoredQuery) -> String {
        self.engine.url(query)
    }

    async fn scrape(
        &self,
        browser: &dyn BrowserProvider,
        query: &SponsoredQuery,
    ) -> Result<Vec<AdRecord>, AdsError> {
        self.engine.scrape(browser, query).await
    }
}

/// LinkedIn Ad Library scraper.
pub struct LinkedInAdLibraryScraper {
    engine: LibraryScraper,
}

impl LinkedInAdLibraryScraper {
    /// Build the scraper with its own ~1 request/second limiter.
    ///
    /// (A dedicated budget: only factory-minted scrapers — see
    /// [`DefaultScraperFactory`] — share the per-library budget.)
    ///
    /// # Errors
    /// [`AdsError::InvalidQuery`] if the limiter policy were rejected.
    pub fn new() -> Result<Self, AdsError> {
        Ok(Self {
            engine: LibraryScraper::new(&LINKEDIN_META, linkedin_url)?,
        })
    }

    /// Build the scraper over an explicitly injected limiter clock.
    ///
    /// Test/production-diagnostic injection; production binaries MUST use
    /// [`MonotonicClock`] (via [`LinkedInAdLibraryScraper::new`]).
    ///
    /// # Errors
    /// [`AdsError::InvalidQuery`] if the limiter policy is rejected.
    #[doc(hidden)]
    pub fn with_clock(clock: Arc<dyn Clock>) -> Result<Self, AdsError> {
        Ok(Self {
            engine: LibraryScraper::with_clock(&LINKEDIN_META, linkedin_url, clock)?,
        })
    }

    /// Build the scraper holding the factory's shared per-library budget.
    pub(crate) fn with_limiter(limiter: Arc<ScrapeRateLimiter>) -> Result<Self, AdsError> {
        Ok(Self {
            engine: LibraryScraper::with_limiter(&LINKEDIN_META, linkedin_url, limiter)?,
        })
    }
}

#[async_trait::async_trait(?Send)]
impl AdLibraryScraper for LinkedInAdLibraryScraper {
    async fn url_for(&self, query: &SponsoredQuery) -> String {
        self.engine.url(query)
    }

    async fn scrape(
        &self,
        browser: &dyn BrowserProvider,
        query: &SponsoredQuery,
    ) -> Result<Vec<AdRecord>, AdsError> {
        self.engine.scrape(browser, query).await
    }
}

// ---------------------------------------------------------------------------
// URL builders
// ---------------------------------------------------------------------------

fn meta_url(query: &SponsoredQuery) -> String {
    let active_status = if query.active_only() { "active" } else { "all" };
    format!(
        "https://www.facebook.com/ads/library/?active_status={active_status}&ad_type=all&country={}&q={}&media_type=all",
        query.region(),
        percent_encode_component(query.keyword()),
    )
}

fn google_url(query: &SponsoredQuery) -> String {
    format!(
        "https://adstransparency.google.com/?region={}&query={}&hl=en",
        query.region(),
        percent_encode_component(query.keyword()),
    )
}

fn linkedin_url(query: &SponsoredQuery) -> String {
    format!(
        "https://www.linkedin.com/ad-library/home?originalSubdomain={}&q={}",
        query.region(),
        percent_encode_component(query.keyword()),
    )
}

/// RFC 3986 query-component percent-encoding: the unreserved set
/// `[A-Za-z0-9-_.~]` passes through byte-for-byte, every other byte becomes
/// uppercase `%XX` (multi-byte UTF-8 sequences encode byte-wise).
fn percent_encode_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push((*byte) as char);
            }
            other => {
                out.push('%');
                out.push(HEX[((*other) >> 4) as usize] as char);
                out.push(HEX[((*other) & 0x0F) as usize] as char);
            }
        }
    }
    out
}

/// Inverse of [`percent_encode_component`] for well-formed escapes: `%XX`
/// hex pairs become their byte; malformed or truncated escapes keep a
/// literal `%`; invalid-UTF-8 outcomes degrade lossily.
fn percent_decode(input: &str) -> String {
    fn hex_value(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
        {
            out.push(high * 16 + low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------
// Document parsing helper (theligi-document DocumentParser implementation)
// ---------------------------------------------------------------------------

/// A light HTML parser implementing [`DocumentParser`]: it strips tags into
/// one text line per element boundary (dropping `<script>`/`<style>` bodies
/// for the EXACT tag name, skipping `<!-- … -->` comment regions wholesale,
/// and decoding the common entities) and extracts `href` links in document
/// order. Deliberately not a full HTML5 parser — the scraping heuristics only
/// need visible text lines and raw links.
struct AdPageTextParser;

#[async_trait::async_trait]
impl DocumentParser for AdPageTextParser {
    async fn parse(&self, raw: &str) -> DocumentResult<Document> {
        Ok(Document {
            text: html_text(raw),
            links: html_links(raw),
            metadata: HashMap::new(),
        })
    }
}

/// Render one text line per element boundary; drop script/style bodies and
/// empty lines, decode common entities, trim.
///
/// Deliberate, documented semantics for the light parser's differentials:
/// * **Comments**: `<!--` … `-->` regions are skipped wholesale, so
///   comment-hidden content can never surface as extractable text. An
///   unterminated comment swallows everything to end of input (fail closed
///   on the region).
/// * **Script/style swallow**: exact tag name only (case-insensitive,
///   checked against the parsed element name, attributes ignored). A tag
///   merely PREFIXED with `script`/`style` (e.g. `<scripted>`,
///   `<styleguide>`) is ordinary markup whose content stays visible text.
/// * **Unterminated open tag** (no closing `>` before end of input): the
///   trailing text is NOT dropped. The tag fragment's remainder is emitted
///   as text and input ends after it. (HTML5 tokenizers discard an
///   EOF-in-tag token and its attribute-position characters entirely; for
///   visible-text extraction, emitting the trailing copy is the
///   extraction-safe trade-off — no page text is silently lost.)
fn html_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let lower = raw.to_ascii_lowercase();
    // `to_ascii_lowercase` preserves byte length, so `lower` offsets index
    // `raw` 1:1; text slices come from `raw` to keep the original case.
    let bytes = lower.as_bytes();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let tag_open = match find_byte(&bytes[cursor..], b'<') {
            Some(rel) => cursor + rel,
            None => {
                out.push_str(&raw[cursor..]);
                break;
            }
        };
        out.push_str(&raw[cursor..tag_open]);
        // Comment region: skip `<!--` … `-->` wholesale.
        if bytes[tag_open..].starts_with(b"<!--") {
            cursor = match next_close_end(&lower, tag_open + 4, "-->") {
                Some(next) => next,
                None => break, // unterminated comment: skip to end of input
            };
            if !out.ends_with('\n') {
                out.push('\n');
            }
            continue;
        }
        let tag_close = match find_byte(&bytes[tag_open..], b'>') {
            Some(rel) => tag_open + rel,
            None => {
                // Unterminated open tag: no closing `>` before end of input.
                // Emit the fragment's remainder as TEXT — trailing page copy
                // stays visible instead of being dropped.
                out.push_str(&raw[tag_open + 1..]);
                break;
            }
        };
        let tag_name = tag_name_in(&lower[tag_open + 1..tag_close]);
        cursor = if tag_name == "script" {
            // Exact tag name only: `<scripted-…>` is ordinary markup.
            match next_close_end(&lower, tag_close + 1, "</script") {
                Some(next) => next,
                None => break,
            }
        } else if tag_name == "style" {
            match next_close_end(&lower, tag_close + 1, "</style") {
                Some(next) => next,
                None => break,
            }
        } else {
            tag_close + 1
        };
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    decode_entities(&out)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The element name inside a tag's `<`…`>` region: the text after an
/// optional leading `/` (close tag) up to the first whitespace or `/`
/// (attribute separator, self-closing marker). The caller passes the
/// lowercased region, so comparisons are case-insensitive by construction.
fn tag_name_in(region: &str) -> &str {
    region
        .trim_start()
        .trim_start_matches('/')
        .split(|c: char| c.is_ascii_whitespace() || c == '/')
        .next()
        .unwrap_or("")
}

/// Offset just past the `>` that closes `close_marker` (e.g. `</script`)
/// when found at or after `from`.
fn next_close_end(lower: &str, from: usize, close_marker: &str) -> Option<usize> {
    let bytes = lower.as_bytes();
    let marker = close_marker.as_bytes();
    if marker.is_empty() || marker.len() > bytes.len() {
        return None;
    }
    if from >= bytes.len() {
        return None;
    }
    for index in from..=(bytes.len() - marker.len()) {
        if bytes[index..].starts_with(marker) {
            return match find_byte(&bytes[index..], b'>') {
                Some(rel) => Some(index + rel + 1),
                None => Some(bytes.len()),
            };
        }
    }
    None
}

/// All `href` values in document order (single- and double-quoted), deduped.
fn html_links(raw: &str) -> Vec<String> {
    let mut links: Vec<String> = Vec::new();
    for marker in ["href=\"", "href='"] {
        collect_links(raw, marker, &mut links);
    }
    links
}

fn collect_links(raw: &str, marker: &str, into: &mut Vec<String>) {
    let quote = (*marker.as_bytes().last().unwrap_or(&b'"')) as char;
    let lower = raw.to_ascii_lowercase();
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find(marker) {
        let value_start = cursor + rel + marker.len();
        let Some(end_rel) = find_byte(&raw.as_bytes()[value_start..], quote as u8) else {
            break;
        };
        let value = &raw[value_start..value_start + end_rel];
        if !value.is_empty() && !into.iter().any(|seen| seen == value) {
            into.push(value.to_string());
        }
        cursor = value_start + end_rel + 1;
    }
}

/// Decode the common HTML entities this light parser recognizes; `&amp;` is
/// decoded last so escaped forms re-decode exactly once.
fn decode_entities(input: &str) -> String {
    input
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    haystack.iter().position(|byte| *byte == needle)
}

// ---------------------------------------------------------------------------
// Extraction heuristics
// ---------------------------------------------------------------------------

/// One recognizable ad card plus the window of lines it was found in.
struct ExtractedCard {
    advertiser: String,
    ad_format: AdFormat,
    /// The window's raw lines, joined with spaces (for topic corroboration).
    window_text: String,
}

/// A card window's line-index span `[start, end)` into the parsed-text
/// lines: the lines strictly after a whole-line trigger, up to
/// [`CARD_WINDOW_LINES`] lines, cut at the next trigger line.
type CardWindowSpan = (usize, usize);

/// Line cap of one card window.
const CARD_WINDOW_LINES: usize = 8;

/// The line-index window after every whole-line trigger: identical windowing
/// to [`extract_cards`], exposed so the login-wall decision can tell page
/// chrome from ad copy inside a card.
fn card_window_spans(lines: &[&str], triggers: &[&str]) -> Vec<CardWindowSpan> {
    let trigger_at = |line: &str| {
        triggers
            .iter()
            .any(|trigger| trigger.eq_ignore_ascii_case(line.trim()))
    };
    let mut spans: Vec<CardWindowSpan> = Vec::new();
    let mut index = 0usize;
    while index < lines.len() {
        if trigger_at(lines[index]) {
            let start = index + 1;
            let mut end = start;
            while end < lines.len() && end - start < CARD_WINDOW_LINES && !trigger_at(lines[end]) {
                end += 1;
            }
            spans.push((start, end));
            index = end.max(index + 1);
        } else {
            index += 1;
        }
    }
    spans
}

/// Whether any login marker reaches a parsed-text line OUTSIDE every card
/// window — page chrome, navigation or redirect copy describing the page
/// itself. Wall wording quoted INSIDE a card's own text (e.g. "log in to
/// continue watching") is ad copy and returns `false`. Triggers with no
/// card-shaped window produce no spans, so marker-bearing page text fails
/// this check (conservative: unrecognized-shape pages wall on raw presence).
fn any_marker_outside_card_windows(markers: &[&str], text: &str, triggers: &[&str]) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    let spans = card_window_spans(&lines, triggers);
    let in_window = |index: usize| {
        spans
            .iter()
            .any(|(start, end)| index >= *start && index < *end)
    };
    lines.iter().enumerate().any(|(index, line)| {
        let lower = line.to_ascii_lowercase();
        !in_window(index) && markers.iter().any(|marker| lower.contains(marker))
    })
}

/// Extract cards: a whole `Sponsored`/`Promoted` trigger line opens a window
/// of up to [`CARD_WINDOW_LINES`] lines (interrupted by the next trigger);
/// the first org-like line in the window is the advertiser; whole-line media
/// markers give the format. Cards dedupe on (advertiser, format) to absorb
/// repeated labels around the same ad.
fn extract_cards(text: &str, triggers: &[&str]) -> Vec<ExtractedCard> {
    let lines: Vec<&str> = text.lines().collect();
    let mut cards: Vec<ExtractedCard> = Vec::new();
    for (start, end) in card_window_spans(&lines, triggers) {
        let window: Vec<&str> = lines[start..end].to_vec();
        let Some(advertiser) = window
            .iter()
            .find(|candidate| looks_like_advertiser(candidate))
            .map(|candidate| (*candidate).trim().to_string())
        else {
            continue; // the label had no recognizable advertiser around it
        };
        let ad_format = format_from_window(&window);
        let window_text = window.join(" ");
        if cards
            .iter()
            .any(|seen| seen.advertiser == advertiser && seen.ad_format == ad_format)
        {
            continue;
        }
        cards.push(ExtractedCard {
            advertiser,
            ad_format,
            window_text,
        });
    }
    cards
}

/// Whole-line media markers → [`AdFormat`]; mixed distinct markers →
/// [`AdFormat::Mixed`]; no marker → [`AdFormat::Unknown`].
fn format_from_window(window: &[&str]) -> AdFormat {
    const VIDEO: &str = "video";
    const IMAGE_MARKERS: &[&str] = &["image", "photo", "picture"];
    const CAROUSEL: &str = "carousel";
    const TEXT: &str = "text";
    let mut seen: Vec<AdFormat> = Vec::new();
    for line in window {
        let lower = line.trim().to_ascii_lowercase();
        let kind = if lower == VIDEO {
            Some(AdFormat::Video)
        } else if IMAGE_MARKERS.contains(&lower.as_str()) {
            Some(AdFormat::Image)
        } else if lower == CAROUSEL {
            Some(AdFormat::Carousel)
        } else if lower == TEXT {
            Some(AdFormat::Text)
        } else if lower == "mixed" {
            Some(AdFormat::Mixed)
        } else {
            None
        };
        if let Some(kind) = kind
            && !seen.contains(&kind)
        {
            seen.push(kind);
        }
    }
    match seen.len() {
        0 => AdFormat::Unknown,
        1 => seen[0],
        _ => AdFormat::Mixed,
    }
}

/// Org-name hints that qualify a line as an advertiser even with a single
/// capitalized word (e.g. "Crane Ltd").
const ORG_HINT_WORDS: &[&str] = &[
    "ltd",
    "limited",
    "inc",
    "llc",
    "gmbh",
    "corp",
    "plc",
    "group",
    "company",
    "solutions",
    "labs",
    "media",
];

/// Org-like heuristic: 2..=64 chars, limited punctuation, no URLs/emails,
/// an org hint word OR at least two capitalized words.
fn looks_like_advertiser(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.len() < 2 || trimmed.len() > 64 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("http") || lower.contains("www.") || lower.contains('@') {
        return false;
    }
    if !trimmed.chars().any(char::is_alphabetic) {
        return false;
    }
    if trimmed
        .chars()
        .any(|c| !(c.is_alphanumeric() || matches!(c, ' ' | '-' | '&' | ',' | '.' | '\'')))
    {
        return false;
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.is_empty() || words.len() > 6 {
        return false;
    }
    if words.iter().any(|word| {
        let stripped = word
            .trim_matches(|c: char| !c.is_ascii_alphanumeric())
            .to_ascii_lowercase();
        ORG_HINT_WORDS.contains(&stripped.as_str())
    }) {
        return true;
    }
    let capitalized = words
        .iter()
        .filter(|word| {
            word.chars()
                .next()
                .is_some_and(|c| c.is_alphabetic() && c.is_uppercase())
        })
        .count();
    capitalized >= 2
}

/// Topic tokens for a card: the query keyword's tokens corroborated by the
/// card's own window text; when none corroborate, the advertiser's tokens.
fn topic_keywords_for(query: &SponsoredQuery, window_text: &str, advertiser: &str) -> Vec<String> {
    let keyword_tokens = tokens(query.keyword());
    let window_tokens = tokens(window_text);
    let corroborated: Vec<String> = keyword_tokens
        .into_iter()
        .filter(|token| window_tokens.contains(token))
        .collect();
    if corroborated.is_empty() {
        tokens(advertiser)
    } else {
        corroborated
    }
}

/// Lowercased alphanumeric tokens of length >= 3, order preserved, deduped.
fn tokens(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for token in text.split(|c: char| !c.is_alphanumeric()) {
        let lower = token.to_ascii_lowercase();
        if lower.chars().count() >= 3 && !out.contains(&lower) {
            out.push(lower);
        }
    }
    out
}

/// Candidate landing page: the first link (percent-decoded) that starts with
/// `http` and is not on a library-internal host. Facebook's
/// `l.facebook.com/l.php?u=<target>` wrappers are unwrapped first.
fn landing_link_from(links: &[String], internal_hosts: &[&str]) -> Option<String> {
    for link in links {
        let decoded = percent_decode(link);
        if let Some(after_u) = decoded.split("l.facebook.com/l.php?u=").nth(1) {
            let target = after_u.split('&').next().unwrap_or_default();
            let unwrapped = percent_decode(target);
            if is_external_link(&unwrapped, internal_hosts) {
                return Some(unwrapped);
            }
        }
        if is_external_link(&decoded, internal_hosts) {
            return Some(decoded);
        }
    }
    None
}

fn is_external_link(candidate: &str, internal_hosts: &[&str]) -> bool {
    let lower = candidate.to_ascii_lowercase();
    candidate.starts_with("http") && !internal_hosts.iter().any(|host| lower.contains(host))
}

// ---------------------------------------------------------------------------
// Factory
// ---------------------------------------------------------------------------

/// The one registry for the rate budgets a factory holds. Keys are created
/// once and never re-minted, so minting scrapers can never mint fresh
/// allowances (M6).
type SharedLimiters = Arc<Mutex<HashMap<AdLibrary, Arc<ScrapeRateLimiter>>>>;

/// Process-wide per-library budgets shared by every default factory
/// (`DefaultScraperFactory::new`): the M6 budget extends from "one factory"
/// to "one process" for real-clock (not injected) construction.
static SHARED_LIMITERS: OnceLock<SharedLimiters> = OnceLock::new();

fn shared_limiters() -> SharedLimiters {
    Arc::clone(SHARED_LIMITERS.get_or_init(|| Arc::new(Mutex::new(HashMap::new()))))
}

/// Maps each [`AdLibrary`] to its concrete scraper implementation.
///
/// The factory holds ONE rate budget per [`AdLibrary`] and hands every
/// minted scraper an [`Arc`] to exactly that budget, so N scrapers for the
/// same library from this factory still enforce a single ~1 req/s
/// per-library allowance together. Default factories (`new`) additionally
/// share one process-wide budget registry; `with_clock` factories keep a
/// private registry so injected clocks stay hermetic.
pub struct DefaultScraperFactory {
    /// The factory's (or the process') shared per-library budgets.
    limiters: SharedLimiters,
    /// The clock newly minted budgets are built over.
    clock: Arc<dyn Clock>,
}

impl DefaultScraperFactory {
    /// Build the factory with the default ~1 req/s-per-library budget over
    /// [`MonotonicClock`], sharing ONE budget registry process-wide.
    ///
    /// # Errors
    /// [`AdsError::InvalidQuery`] if a budget's policy were rejected at
    /// mint time (it cannot be with the fixed policy, but minting stays
    /// fail-closed).
    pub fn new() -> Result<Self, AdsError> {
        Ok(Self {
            limiters: shared_limiters(),
            clock: Arc::new(MonotonicClock::new()),
        })
    }

    /// Build the factory over an explicitly injected clock
    /// (`daf_resilience::Clock`), mirroring the scraper injection API.
    ///
    /// Test/production-diagnostic injection; production binaries MUST use
    /// [`MonotonicClock`] (via [`DefaultScraperFactory::new`]). The
    /// injected-clock budget registry is private to this factory value, so
    /// tests observe exactly the factory they built.
    ///
    /// # Errors
    /// [`AdsError::InvalidQuery`] if a budget's policy is rejected.
    #[doc(hidden)]
    pub fn with_clock(clock: Arc<dyn Clock>) -> Result<Self, AdsError> {
        Ok(Self {
            limiters: Arc::new(Mutex::new(HashMap::new())),
            clock,
        })
    }

    /// Build the scraper for `library`, granting it an [`Arc`] to the
    /// factory's ONE per-library rate budget (all scrapers for a library
    /// from this factory — and, for default factories, from this process —
    /// enforce a single ~1 req/s allowance together).
    ///
    /// # Errors
    /// [`AdsError::InvalidQuery`] if the budget's policy is rejected.
    pub fn scraper_for(&self, library: &AdLibrary) -> Result<Box<dyn AdLibraryScraper>, AdsError> {
        let limiter = self.limiter_for(library)?;
        let scraper: Box<dyn AdLibraryScraper> = match library {
            AdLibrary::LinkedInAdLibrary => {
                Box::new(LinkedInAdLibraryScraper::with_limiter(limiter)?)
            }
            AdLibrary::MetaAdLibrary => Box::new(MetaAdLibraryScraper::with_limiter(limiter)?),
            AdLibrary::GoogleAdsTransparency => {
                Box::new(GoogleAdsTransparencyScraper::with_limiter(limiter)?)
            }
        };
        Ok(scraper)
    }

    /// The shared budget for `library`: mint once, then hand out clones.
    fn limiter_for(&self, library: &AdLibrary) -> Result<Arc<ScrapeRateLimiter>, AdsError> {
        let mut registry = self.lock_registry();
        if let Some(shared) = registry.get(library) {
            return Ok(Arc::clone(shared));
        }
        let minted = Arc::new(ScrapeRateLimiter::with_clock(Arc::clone(&self.clock))?);
        registry.insert(*library, Arc::clone(&minted));
        Ok(minted)
    }

    /// Lock the budget registry. A poisoned registry is recovered
    /// deterministically — the map itself is intact — and logged.
    fn lock_registry(&self) -> MutexGuard<'_, HashMap<AdLibrary, Arc<ScrapeRateLimiter>>> {
        match self.limiters.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                tracing::warn!("factory budget registry poisoned; recovering the intact map");
                poisoned.into_inner()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daf_resilience::FrozenClock;
    use proptest::prelude::*;
    use theligi_browser::{NoopBrowser, WebDriverSession};

    // ------------------------------------------------------------------
    // Fixtures (embedded HTML strings; hermetic — no network)
    // ------------------------------------------------------------------

    const META_CARDS_HTML: &str = r#"<html><body>
<nav>Ad Library</nav>
<div>Sponsored</div>
<div>Crane Solutions Ltd</div>
<div>Video</div>
<div>Safety starts with certified lifting.</div>
<a href="https://l.facebook.com/l.php?u=https%3A%2F%2Fcrane-solutions.example%2Flanding&amp;h=abc">Preview</a>
<div>Sponsored</div>
<div>Certs &amp; Rigs IE</div>
<div>Image</div>
</body></html>"#;

    const LINKEDIN_CARDS_HTML: &str = r#"<html><body>
<header>Ad Library</header>
<div>Promoted</div>
<div>CraneGroup Ireland</div>
<div>Image</div>
<div>Crane safety starts with verified rig inspections.</div>
<a href="/away?u=https%3A%2F%2Fcranegroup.example%2Foffer">Learn more</a>
<a href="https://cranegroup.example/offer">Open</a>
</body></html>"#;

    const GOOGLE_CARDS_HTML: &str = r#"<html><body>
<header>Ads Transparency Center</header>
<div>Sponsored</div>
<div>GreenEnergy GmbH</div>
<div>Video</div>
<div>Clean energy for every home.</div>
</body></html>"#;

    const GOOGLE_ZERO_RESULTS_HTML: &str = r#"<html><body>
<header>Ads Transparency Center</header>
<main>No results found</main>
</body></html>"#;

    /// A Google shell: title text only, results injected by script.
    const GOOGLE_SPA_SHELL_HTML: &str = r#"<html>
<head><title>Ads Transparency Center</title></head>
<body><div id="root"></div><script>var boot={"sponsored":false};</script></body>
</html>"#;

    const META_EMPTY_HTML: &str = r#"<html><body>
<nav>Ad Library</nav>
<p class="active">Showing active results only.</p>
</body></html>"#;

    const META_LOGIN_HTML: &str = r#"<html><body>
<h1>Log into Facebook</h1>
<p>You must log in to continue.</p>
</body></html>"#;

    const LINKEDIN_LOGIN_HTML: &str = r#"<html><body>
<h1>Sign in to LinkedIn</h1>
<p>Sign up to continue, or log in to view the Ad Library.</p>
<span>authwall</span>
</body></html>"#;

    /// The whole recognizable page shape is hidden inside a comment: the
    /// parser must not surface comment content, and the shape decision must
    /// refuse honestly instead of extracting from hidden markup.
    const META_COMMENT_HIDDEN_HTML: &str = r#"<html><body>
<!-- <nav>Ad Library</nav> <div>Sponsored</div> <div>Crane Solutions Ltd</div> <div>Video</div> -->
<p>Nothing else renders here.</p>
</body></html>"#;

    /// A recognized-shape page whose card text quotes a login-wall marker:
    /// wall wording inside an ad's own copy is NOT a login wall (M8), the
    /// card must still extract records.
    const META_AD_TEXT_WITH_WALL_WORDS_HTML: &str = r#"<html><body>
<nav>Ad Library</nav>
<div>Sponsored</div>
<div>Crane Solutions Ltd</div>
<div>Video</div>
<div>Log in to continue watching after the sponsored clip.</div>
<a href="https://crane-solutions.example/landing">Preview</a>
</body></html>"#;

    /// Browser fixture: a fixed page source for every `open`.
    struct FixtureBrowser {
        page: &'static str,
    }

    #[async_trait::async_trait]
    impl BrowserProvider for FixtureBrowser {
        async fn open(&self, _url: &str) -> theligi_browser::Result<String> {
            Ok(self.page.to_string())
        }
        async fn click(&self, _selector: &str) -> theligi_browser::Result<()> {
            Err(BrowserError::Session(
                "fixture browser does not click".to_string(),
            ))
        }
        async fn type_text(&self, _selector: &str, _text: &str) -> theligi_browser::Result<()> {
            Err(BrowserError::Session(
                "fixture browser does not type".to_string(),
            ))
        }
        async fn screenshot(&self) -> theligi_browser::Result<Vec<u8>> {
            Err(BrowserError::Session(
                "fixture browser does not screenshot".to_string(),
            ))
        }
        async fn close(&self) -> theligi_browser::Result<()> {
            Ok(())
        }
    }

    // ------------------------------------------------------------------
    // URL builders
    // ------------------------------------------------------------------

    #[tokio::test]
    async fn url_builders_are_exact_for_fixed_inputs_including_reserved_chars() {
        let meta = MetaAdLibraryScraper::new().unwrap();
        let google = GoogleAdsTransparencyScraper::new().unwrap();
        let linkedin = LinkedInAdLibraryScraper::new().unwrap();

        let query = SponsoredQuery::new("crane rigs & loads", "US", true).unwrap();
        assert_eq!(
            meta.url_for(&query).await,
            "https://www.facebook.com/ads/library/?active_status=active&ad_type=all&country=US&q=crane%20rigs%20%26%20loads&media_type=all"
        );
        let all_query = SponsoredQuery::new("crane rigs & loads", "US", false).unwrap();
        assert_eq!(
            meta.url_for(&all_query).await,
            "https://www.facebook.com/ads/library/?active_status=all&ad_type=all&country=US&q=crane%20rigs%20%26%20loads&media_type=all"
        );
        let google_query = SponsoredQuery::new("green energy", "IE", true).unwrap();
        assert_eq!(
            google.url_for(&google_query).await,
            "https://adstransparency.google.com/?region=IE&query=green%20energy&hl=en"
        );
        let linkedin_query = SponsoredQuery::new("rig inspections & audits", "IE", true).unwrap();
        assert_eq!(
            linkedin.url_for(&linkedin_query).await,
            "https://www.linkedin.com/ad-library/home?originalSubdomain=IE&q=rig%20inspections%20%26%20audits"
        );
    }

    // ------------------------------------------------------------------
    // Percent encoder / decoder
    // ------------------------------------------------------------------

    #[test]
    fn percent_encoder_and_decoder_unit_cases() {
        assert_eq!(
            percent_encode_component("green-energy_v2.0~x"),
            "green-energy_v2.0~x"
        );
        assert_eq!(
            percent_encode_component("crane rigs & loads"),
            "crane%20rigs%20%26%20loads"
        );
        assert_eq!(
            percent_encode_component("héllo wörld"),
            "h%C3%A9llo%20w%C3%B6rld"
        );
        assert_eq!(percent_encode_component("100%"), "100%25");
        assert_eq!(percent_encode_component(""), "");

        assert_eq!(
            percent_decode("crane%20rigs%20%26%20loads"),
            "crane rigs & loads"
        );
        assert_eq!(percent_decode("h%C3%A9llo"), "héllo");
        assert_eq!(percent_decode("%2"), "%2");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode(""), "");
    }

    const PROP_ALPHABET: &[char] = &[
        'a', 'x', '9', '-', '_', '.', '~', ' ', '&', '%', '+', 'é', '\n', '\x01', '"',
    ];

    proptest! {
        #[test]
        fn property_percent_encode_round_trips_via_own_decoder(
            keyword in prop::collection::vec(proptest::sample::select(PROP_ALPHABET), 0..24)
                .prop_map(|chars| chars.into_iter().collect::<String>())
        ) {
            let encoded = percent_encode_component(&keyword);
            prop_assert!(encoded.is_ascii(), "encoder must emit ASCII only: {encoded:?}");
            prop_assert_eq!(percent_decode(&encoded), keyword.clone());
        }
    }

    /// The lossless-encoding contract from the proptest above, spelled out
    /// as a deterministic battery: newlines, control bytes and quotes must
    /// all encode to ASCII and round-trip byte-for-byte.
    #[test]
    fn percent_encoder_is_lossless_for_the_control_newline_quote_battery() {
        for keyword in [
            "a\nb",
            "a\u{01}b",
            "a\"b",
            "crane\nrigs\u{01}\"loads",
            "line one\nline two \"quoted\"\u{01} end",
        ] {
            let encoded = percent_encode_component(keyword);
            assert!(
                encoded.is_ascii(),
                "encoder must emit ASCII only for {keyword:?}: {encoded:?}"
            );
            assert_eq!(
                percent_decode(&encoded),
                keyword,
                "percent encoding must round-trip losslessly for {keyword:?}"
            );
        }
    }

    // ------------------------------------------------------------------
    // Light-parser differentials (M8): comments, tag prefixes, truncation
    // ------------------------------------------------------------------

    #[test]
    fn html_comments_are_skipped_wholesale_even_with_tag_like_content() {
        let text = html_text("<p>a</p><!-- <nav>Ad Library</nav> keep > this -->b");
        assert!(text.lines().any(|line| line == "a"));
        assert!(text.lines().any(|line| line == "b"));
        assert!(!text.contains("Ad Library"));
        assert!(
            !text.contains("this"),
            "comment body must not surface: {text:?}"
        );
    }

    #[test]
    fn unterminated_comments_swallow_to_end_of_input() {
        let text = html_text("<p>visible</p><!-- <div>Sponsored</div>truncated hidden");
        assert!(text.lines().any(|line| line == "visible"));
        assert!(!text.contains("Sponsored"));
        assert!(!text.contains("hidden"));
        assert!(!text.contains("truncated"));
    }

    #[test]
    fn script_and_style_swallow_only_the_exact_tag_name() {
        // `<scripted>` is an unknown element, NOT a script: its content and
        // the text after it are ordinary visible text.
        let text = html_text("<scripted>x</scripted>text");
        assert!(text.lines().any(|line| line == "text"), "got: {text:?}");
        assert!(text.lines().any(|line| line == "x"), "got: {text:?}");

        // The real script element body is still swallowed, whatever its
        // script content pretends to mark up.
        let real = html_text("<p>before</p><script>var boot={\"sponsored\":false};</script>after");
        assert!(real.lines().any(|line| line == "before"));
        assert!(real.lines().any(|line| line == "after"));
        assert!(!real.contains("sponsored"));
        assert!(!real.contains("var boot"));

        // Style: exact name swallow, prefix tag stays visible.
        let style = html_text("<style>p{}</style>tail");
        assert!(style.lines().any(|line| line == "tail"));
        assert!(!style.contains("p{}"));
        let styleguide = html_text("<styleguide>guide</styleguide>after");
        assert!(styleguide.lines().any(|line| line == "guide"));
        assert!(styleguide.lines().any(|line| line == "after"));

        // Case-insensitive exact match still swallows.
        let upper = html_text("<SCRIPT>var a=1;</SCRIPT>ok");
        assert!(upper.lines().any(|line| line == "ok"));
        assert!(!upper.contains("var a"));
    }

    #[test]
    fn unterminated_tags_keep_trailing_text_visible() {
        let text = html_text("<body><p>Sponsored</p>\n<div class=\"card-open\nTrailing crane copy");
        assert!(
            text.lines().any(|line| line == "Trailing crane copy"),
            "trailing text must survive an unterminated tag: {text:?}"
        );
        assert!(text.lines().any(|line| line == "Sponsored"));
    }

    #[tokio::test]
    async fn comment_hidden_card_is_not_extractable_and_shape_refuses_honestly() {
        // Unit guarantee: comment-hidden markup neither shapes nor extracts.
        let text = html_text(META_COMMENT_HIDDEN_HTML);
        assert!(!text.contains("Crane Solutions"));
        assert!(!text.contains("Sponsored"));
        assert!(!text.contains("Ad Library"));
        assert!(
            text.lines()
                .any(|line| line == "Nothing else renders here.")
        );

        let scraper = MetaAdLibraryScraper::new().unwrap();
        let browser = FixtureBrowser {
            page: META_COMMENT_HIDDEN_HTML,
        };
        let query = SponsoredQuery::new("crane safety", "US", true).unwrap();
        let error = scraper.scrape(&browser, &query).await.unwrap_err();
        assert!(matches!(
            error,
            AdsError::PageShapeUnknown {
                library: AdLibrary::MetaAdLibrary
            }
        ));
    }

    #[tokio::test]
    async fn wall_wording_inside_card_text_extracts_records_not_login_wall() {
        let scraper = MetaAdLibraryScraper::new().unwrap();
        let browser = FixtureBrowser {
            page: META_AD_TEXT_WITH_WALL_WORDS_HTML,
        };
        let query = SponsoredQuery::new("crane safety", "US", true).unwrap();
        let records = scraper.scrape(&browser, &query).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].advertiser, "Crane Solutions Ltd");
        assert_eq!(records[0].ad_format, AdFormat::Video);
    }

    // ------------------------------------------------------------------
    // Query validation
    // ------------------------------------------------------------------

    #[test]
    fn sponsored_query_validates_fail_closed() {
        let ok = SponsoredQuery::new("crane safety", "US", true).unwrap();
        assert_eq!(ok.keyword(), "crane safety");
        assert_eq!(ok.region(), "US");
        assert!(ok.active_only());
        assert!(SponsoredQuery::new("crane safety", "IE2421", true).is_ok());

        assert!(matches!(
            SponsoredQuery::new("", "US", true),
            Err(AdsError::InvalidQuery(_))
        ));
        assert!(matches!(
            SponsoredQuery::new("   ", "US", true),
            Err(AdsError::InvalidQuery(_))
        ));
        assert!(matches!(
            SponsoredQuery::new("crane", "", true),
            Err(AdsError::InvalidQuery(_))
        ));
        assert!(matches!(
            SponsoredQuery::new("crane", "us", true),
            Err(AdsError::InvalidQuery(_))
        ));
        assert!(matches!(
            SponsoredQuery::new("crane", "U$S", true),
            Err(AdsError::InvalidQuery(_))
        ));
        assert!(matches!(
            SponsoredQuery::new("crane", "IE-NM", true),
            Err(AdsError::InvalidQuery(_))
        ));
        assert!(matches!(
            SponsoredQuery::new("crane", "TOOLONG", true),
            Err(AdsError::InvalidQuery(_))
        ));
        assert!(matches!(
            SponsoredQuery::new("crane", "TOOLONGX", true),
            Err(AdsError::InvalidQuery(_))
        ));
    }

    // ------------------------------------------------------------------
    // Extraction per library
    // ------------------------------------------------------------------

    #[tokio::test]
    async fn meta_cards_extract_advertiser_format_topics_and_landing() {
        let scraper = MetaAdLibraryScraper::new().unwrap();
        let browser = FixtureBrowser {
            page: META_CARDS_HTML,
        };
        let query = SponsoredQuery::new("crane safety", "US", true).unwrap();

        let records = scraper.scrape(&browser, &query).await.unwrap();
        assert_eq!(records.len(), 2);
        let first = &records[0];
        assert_eq!(first.library, AdLibrary::MetaAdLibrary);
        assert_eq!(first.advertiser, "Crane Solutions Ltd");
        assert_eq!(first.ad_format, AdFormat::Video);
        assert_eq!(
            first.topic_keywords,
            vec!["crane".to_string(), "safety".to_string()]
        );
        assert_eq!(
            first.landing_url.as_deref(),
            Some("https://crane-solutions.example/landing")
        );
        assert_eq!(first.regions, vec!["US".to_string()]);
        assert_eq!(
            first.raw_content_hash,
            blake3::hash(META_CARDS_HTML.as_bytes())
                .to_hex()
                .to_string()
        );
        assert_eq!(first.raw_content_hash.len(), 64);

        let second = &records[1];
        assert_eq!(second.advertiser, "Certs & Rigs IE");
        assert_eq!(second.ad_format, AdFormat::Image);
        assert_eq!(
            second.topic_keywords,
            vec!["certs".to_string(), "rigs".to_string()]
        );
    }

    #[tokio::test]
    async fn linkedin_cards_skip_internal_redirect_and_take_external_landing() {
        let scraper = LinkedInAdLibraryScraper::new().unwrap();
        let browser = FixtureBrowser {
            page: LINKEDIN_CARDS_HTML,
        };
        let query = SponsoredQuery::new("crane safety", "IE", true).unwrap();

        let records = scraper.scrape(&browser, &query).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].library, AdLibrary::LinkedInAdLibrary);
        assert_eq!(records[0].advertiser, "CraneGroup Ireland");
        assert_eq!(records[0].ad_format, AdFormat::Image);
        assert_eq!(
            records[0].topic_keywords,
            vec!["crane".to_string(), "safety".to_string()]
        );
        assert_eq!(
            records[0].landing_url.as_deref(),
            Some("https://cranegroup.example/offer")
        );
        assert_eq!(records[0].regions, vec!["IE".to_string()]);
    }

    #[tokio::test]
    async fn google_cards_extract_advertiser_format_and_topics() {
        let scraper = GoogleAdsTransparencyScraper::new().unwrap();
        let browser = FixtureBrowser {
            page: GOOGLE_CARDS_HTML,
        };
        let query = SponsoredQuery::new("clean energy", "US", false).unwrap();

        let records = scraper.scrape(&browser, &query).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].advertiser, "GreenEnergy GmbH");
        assert_eq!(records[0].ad_format, AdFormat::Video);
        assert_eq!(
            records[0].topic_keywords,
            vec!["clean".to_string(), "energy".to_string()]
        );
        assert_eq!(records[0].landing_url, None);
        assert!(records[0].first_seen.is_none());
        assert!(records[0].last_seen.is_none());
    }

    #[tokio::test]
    async fn recognized_shapes_with_zero_cards_are_honest_empty_results() {
        let scraper = GoogleAdsTransparencyScraper::new().unwrap();
        let browser = FixtureBrowser {
            page: GOOGLE_ZERO_RESULTS_HTML,
        };
        let query = SponsoredQuery::new("clean energy", "US", true).unwrap();
        let records = scraper.scrape(&browser, &query).await.unwrap();
        assert!(records.is_empty());

        let scraper = MetaAdLibraryScraper::new().unwrap();
        let browser = FixtureBrowser {
            page: META_EMPTY_HTML,
        };
        let query = SponsoredQuery::new("crane safety", "US", true).unwrap();
        let records = scraper.scrape(&browser, &query).await.unwrap();
        assert!(records.is_empty());
    }

    // ------------------------------------------------------------------
    // Fail-closed walls and shapes
    // ------------------------------------------------------------------

    #[tokio::test]
    async fn login_walls_fail_closed_with_typed_errors() {
        let scraper = MetaAdLibraryScraper::new().unwrap();
        let browser = FixtureBrowser {
            page: META_LOGIN_HTML,
        };
        let query = SponsoredQuery::new("crane safety", "US", true).unwrap();
        let error = scraper.scrape(&browser, &query).await.unwrap_err();
        assert!(matches!(
            error,
            AdsError::LoginWallDetected {
                library: AdLibrary::MetaAdLibrary
            }
        ));

        let scraper = LinkedInAdLibraryScraper::new().unwrap();
        let browser = FixtureBrowser {
            page: LINKEDIN_LOGIN_HTML,
        };
        let query = SponsoredQuery::new("crane safety", "IE", true).unwrap();
        let error = scraper.scrape(&browser, &query).await.unwrap_err();
        assert!(matches!(
            error,
            AdsError::LoginWallDetected {
                library: AdLibrary::LinkedInAdLibrary
            }
        ));
    }

    #[tokio::test]
    async fn google_spa_shell_fails_closed_page_shape_unknown() {
        let scraper = GoogleAdsTransparencyScraper::new().unwrap();
        let browser = FixtureBrowser {
            page: GOOGLE_SPA_SHELL_HTML,
        };
        let query = SponsoredQuery::new("clean energy", "US", true).unwrap();
        let error = scraper.scrape(&browser, &query).await.unwrap_err();
        assert!(matches!(
            error,
            AdsError::PageShapeUnknown {
                library: AdLibrary::GoogleAdsTransparency
            }
        ));
    }

    #[tokio::test]
    async fn browser_transport_errors_surface_typed() {
        let scraper = MetaAdLibraryScraper::new().unwrap();
        let query = SponsoredQuery::new("crane safety", "US", true).unwrap();
        let error = scraper.scrape(&NoopBrowser, &query).await.unwrap_err();
        assert!(matches!(error, AdsError::Browser(BrowserError::Session(_))));
    }

    // ------------------------------------------------------------------
    // Rate limiting (daf-resilience LeakyBucket, exact published API)
    // ------------------------------------------------------------------

    #[test]
    fn rate_limiter_refuses_then_refills_at_one_per_second() {
        let clock = Arc::new(FrozenClock::new(0));
        let limiter = ScrapeRateLimiter::with_clock(Arc::clone(&clock) as Arc<dyn Clock>).unwrap();
        limiter.try_acquire().unwrap();
        assert!(matches!(
            limiter.try_acquire(),
            Err(AdsError::RateLimitExceeded)
        ));
        clock.set_millis(999);
        assert!(matches!(
            limiter.try_acquire(),
            Err(AdsError::RateLimitExceeded)
        ));
        clock.set_millis(1000);
        limiter.try_acquire().unwrap();
        assert!(matches!(
            limiter.try_acquire(),
            Err(AdsError::RateLimitExceeded)
        ));
    }

    #[tokio::test]
    async fn scrape_refuses_the_second_immediate_query_rate_limited() {
        let clock = Arc::new(FrozenClock::new(0));
        let scraper =
            GoogleAdsTransparencyScraper::with_clock(Arc::clone(&clock) as Arc<dyn Clock>).unwrap();
        let browser = FixtureBrowser {
            page: GOOGLE_CARDS_HTML,
        };
        let query = SponsoredQuery::new("clean energy", "US", true).unwrap();

        let first = scraper.scrape(&browser, &query).await.unwrap();
        assert!(!first.is_empty());
        assert!(matches!(
            scraper.scrape(&browser, &query).await,
            Err(AdsError::RateLimitExceeded)
        ));
        clock.set_millis(1000);
        let third = scraper.scrape(&browser, &query).await.unwrap();
        assert!(!third.is_empty());
    }

    // ------------------------------------------------------------------
    // Provenance + message envelope
    // ------------------------------------------------------------------

    #[test]
    fn ads_provenance_is_complete_and_stamps_the_expected_constants() {
        let hash = blake3::hash(b"fixture page source").to_hex().to_string();
        let provenance = AdsProvenance::now(
            AdLibrary::GoogleAdsTransparency,
            "https://adstransparency.google.com/?region=US&query=crane&hl=en",
            hash,
        );
        assert!(!provenance.url.is_empty());
        assert_ne!(provenance.retrieved_at_ms, 0);
        assert_eq!(provenance.content_hash.len(), 64);
        assert!(
            provenance
                .content_hash
                .chars()
                .all(|c| c.is_ascii_hexdigit())
        );
        assert_eq!(provenance.acquisition_method, "browser_scrape");
        assert_eq!(provenance.extraction_rule_version, "ad-library-scrape-v1");
        assert_eq!(provenance.parser_version, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn ads_ingest_message_envelope_round_trips_through_serde() {
        let hash = blake3::hash(META_CARDS_HTML.as_bytes())
            .to_hex()
            .to_string();
        let query = SponsoredQuery::new("crane safety", "US", true).unwrap();
        let record = AdRecord {
            library: AdLibrary::MetaAdLibrary,
            advertiser: "Crane Solutions Ltd".to_string(),
            ad_format: AdFormat::Video,
            topic_keywords: vec!["crane".to_string(), "safety".to_string()],
            landing_url: Some("https://crane-solutions.example/landing".to_string()),
            first_seen: None,
            last_seen: None,
            regions: vec![query.region().to_string()],
            raw_content_hash: hash,
        };
        let message = AdsIngestMessage::new(
            vec![record],
            AdsProvenance::now(
                AdLibrary::MetaAdLibrary,
                "https://www.facebook.com/ads/library/?q=crane",
                blake3::hash(META_CARDS_HTML.as_bytes())
                    .to_hex()
                    .to_string(),
            ),
        );
        let envelope = message.into_envelope();
        let serialized = serde_json::to_string(&envelope).unwrap();
        let deserialized: MessageEnvelope<AdsIngestMessage> =
            serde_json::from_str(&serialized).unwrap();
        assert_eq!(deserialized.schema_version.as_str(), "1");
        assert_eq!(deserialized.payload.records.len(), 1);
        assert_eq!(
            deserialized.payload.provenance.acquisition_method,
            "browser_scrape"
        );
        assert_ne!(deserialized.correlation_id.0, deserialized.causation_id.0);
        assert_eq!(
            serde_json::to_string(&deserialized.payload).unwrap(),
            serde_json::to_string(&envelope.payload).unwrap()
        );
    }

    // ------------------------------------------------------------------
    // Factory
    // ------------------------------------------------------------------

    #[tokio::test]
    async fn factory_maps_every_supported_library() {
        let factory = DefaultScraperFactory::new().unwrap();
        let query = SponsoredQuery::new("crane", "US", true).unwrap();
        for (library, prefix) in [
            (
                AdLibrary::MetaAdLibrary,
                "https://www.facebook.com/ads/library/",
            ),
            (
                AdLibrary::GoogleAdsTransparency,
                "https://adstransparency.google.com/",
            ),
            (
                AdLibrary::LinkedInAdLibrary,
                "https://www.linkedin.com/ad-library/home",
            ),
        ] {
            let scraper = factory.scraper_for(&library).expect("factory must build");
            let url = scraper.url_for(&query).await;
            assert!(
                url.starts_with(prefix),
                "unexpected url for {library}: {url}"
            );
        }
    }

    #[tokio::test]
    async fn factory_minted_scrapers_share_one_per_library_budget() {
        let clock = Arc::new(FrozenClock::new(0));
        let factory =
            DefaultScraperFactory::with_clock(Arc::clone(&clock) as Arc<dyn Clock>).unwrap();
        let browser = FixtureBrowser {
            page: GOOGLE_CARDS_HTML,
        };
        let query = SponsoredQuery::new("clean energy", "US", true).unwrap();

        // Two distinct scraper values minted from ONE factory hold ONE
        // budget for the library: back-to-back scrapes drain it from the
        // second scrape on (both scrapers refuse together).
        let first = factory
            .scraper_for(&AdLibrary::GoogleAdsTransparency)
            .unwrap();
        let second = factory
            .scraper_for(&AdLibrary::GoogleAdsTransparency)
            .unwrap();
        let granted = first.scrape(&browser, &query).await.unwrap();
        assert!(!granted.is_empty());
        for attempt in 1..10 {
            assert!(
                matches!(
                    second.scrape(&browser, &query).await,
                    Err(AdsError::RateLimitExceeded)
                ),
                "back-to-back scrape {attempt} must refuse (shared budget)"
            );
        }
        assert!(matches!(
            first.scrape(&browser, &query).await,
            Err(AdsError::RateLimitExceeded)
        ));

        // A different library has its OWN budget inside the same factory.
        let meta = factory.scraper_for(&AdLibrary::MetaAdLibrary).unwrap();
        let meta_browser = FixtureBrowser {
            page: META_CARDS_HTML,
        };
        let meta_query = SponsoredQuery::new("crane safety", "US", true).unwrap();
        let meta_records = meta.scrape(&meta_browser, &meta_query).await.unwrap();
        assert!(!meta_records.is_empty());

        // One refill refills the SHARED budget, whichever scraper drains it.
        clock.set_millis(1000);
        let after_refill = second.scrape(&browser, &query).await.unwrap();
        assert!(!after_refill.is_empty());
        assert!(matches!(
            first.scrape(&browser, &query).await,
            Err(AdsError::RateLimitExceeded)
        ));
    }

    #[tokio::test]
    async fn default_factories_share_one_process_wide_per_library_budget() {
        let first = DefaultScraperFactory::new().unwrap();
        let second = DefaultScraperFactory::new().unwrap();
        let browser = FixtureBrowser {
            page: GOOGLE_ZERO_RESULTS_HTML,
        };
        let query = SponsoredQuery::new("clean energy", "US", true).unwrap();
        let left = first
            .scraper_for(&AdLibrary::GoogleAdsTransparency)
            .unwrap();
        let right = second
            .scraper_for(&AdLibrary::GoogleAdsTransparency)
            .unwrap();
        left.scrape(&browser, &query).await.unwrap();
        assert!(matches!(
            right.scrape(&browser, &query).await,
            Err(AdsError::RateLimitExceeded)
        ));
    }

    // ------------------------------------------------------------------
    // Live smoke (gated on driver availability; never panics)
    // ------------------------------------------------------------------

    #[tokio::test]
    async fn live_smoke_when_driver_available() {
        let session = WebDriverSession::new("http://127.0.0.1:9515");
        if session.launch().await.is_err() {
            eprintln!("skipped: no chromedriver");
            return;
        }
        let scraper = match GoogleAdsTransparencyScraper::new() {
            Ok(scraper) => scraper,
            Err(_) => {
                let _ = session.close().await;
                return;
            }
        };
        let query = match SponsoredQuery::new("certified crane safety", "US", true) {
            Ok(query) => query,
            Err(_) => {
                let _ = session.close().await;
                return;
            }
        };
        let records = match scraper.scrape(&session, &query).await {
            Ok(records) => records,
            Err(_) => {
                eprintln!("skipped: live scrape unavailable (network or page drift)");
                let _ = session.close().await;
                return;
            }
        };
        if records.is_empty() {
            eprintln!("skipped: live page rendered zero cards");
            let _ = session.close().await;
            return;
        }
        // Provenance completeness only — live page content may vary.
        let provenance = AdsProvenance::now(
            AdLibrary::GoogleAdsTransparency,
            scraper.url_for(&query).await,
            records[0].raw_content_hash.clone(),
        );
        assert!(!provenance.url.is_empty());
        assert_ne!(provenance.retrieved_at_ms, 0);
        assert_eq!(provenance.content_hash.len(), 64);
        assert!(
            provenance
                .content_hash
                .chars()
                .all(|c| c.is_ascii_hexdigit())
        );
        assert_eq!(provenance.acquisition_method, "browser_scrape");
        assert_eq!(provenance.extraction_rule_version, "ad-library-scrape-v1");
        assert!(!provenance.parser_version.is_empty());
        let _ = session.close().await;
    }
}
