//! # theligi-ads
//!
//! Live ad-library acquisition adapter over the browser stack: LinkedIn Ad
//! Library, Meta Ad Library, Google Ads Transparency Center. Every scrape is
//! rate limited (one `daf_resilience::LeakyBucket` slot per second), carried
//! by the browser transport (`theligi-browser`), parsed through
//! `theligi-document`, hashed with BLAKE3, and stamped with full provenance
//! before riding a typed `theligi-message` envelope. Fail-closed on login
//! walls and unknown page shapes; never sleeps/spins on rate pressure; never
//! mutates a store directly.
//!
//! See `@specs/SPEC.toml` `[ads]` and `@specs/SUBSYSTEM.toml` `[ads]`.

#![warn(missing_docs)]
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Test bodies may use `.expect`/`.unwrap`/`assert!`-style panics; production
// code may not (the lints above still hold for every non-test target).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod library;

pub use library::{
    ACQUISITION_METHOD, AdFormat, AdLibrary, AdLibraryScraper, AdRecord, AdsError,
    AdsIngestMessage, AdsProvenance, DefaultScraperFactory, EXTRACTION_RULE_VERSION,
    GoogleAdsTransparencyScraper, LinkedInAdLibraryScraper, MetaAdLibraryScraper,
    ScrapeRateLimiter, SponsoredQuery,
};
