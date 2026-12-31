//! Browser engine targets behind the W3C WebDriver seam.
//!
//! `theligi-browser` speaks the W3C WebDriver wire protocol itself, so any
//! engine that ships a WebDriver service is drivable without a new
//! dependency:
//!
//! * **Chromium** via `chromedriver` (the reference WebDriver service).
//! * **Ladybird** via `ladybird-driver` — Ladybird ships a native W3C
//!   WebDriver service (`ladybird-driver --headless --listen-address
//!   127.0.0.1 --port N`, capabilities `{"ladybird:headless": true}`,
//!   plus `/url`, `/execute/sync`, `/screenshot` and `--resource-map`
//!   local-resource substitution per upstream `Documentation/WebDriver.md`).
//! * **Firefox** via `geckodriver`.
//!
//! Chromium CDP integration (e.g. `chromiumoxide`) is intentionally
//! deferred until a scraping flow genuinely needs DevTools-only surface;
//! WebDriver suffices for both engines above (single W3C seam, one client,
//! no duplicated protocol code).

use serde::{Deserialize, Serialize};

use crate::BrowserError;

/// A drivable WebDriver engine target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrowserEngine {
    /// Chromium through `chromedriver` on the standard `--port`.
    Chromedriver(u16),
    /// Ladybird through its native `ladybird-driver` service.
    Ladybird {
        /// Absolute or PATH-resolvable path to the `ladybird-driver` binary.
        binary: String,
        /// TCP port for the WebDriver service.
        port: u16,
    },
    /// Firefox through `geckodriver`.
    Geckodriver(u16),
}

/// Well-known chromedriver port.
pub const CHROMEDRIVER_PORT: u16 = 9515;
/// Well-known geckodriver port.
pub const GECKODRIVER_PORT: u16 = 4444;
/// Well-knownLadybird default WebDriver port.
pub const LADYBIRD_PORT: u16 = 9222;

impl Default for BrowserEngine {
    fn default() -> Self {
        Self::Chromedriver(CHROMEDRIVER_PORT)
    }
}

impl BrowserEngine {
    /// Parse the config strings used across the workspace (`"chromium"`,
    /// `"ladybird"`, `"firefox"`; optional `:port` and `@binary` suffixes).
    ///
    /// # Errors
    /// Typed error on unknown engine names or malformed ports/binary paths.
    pub fn parse(spec: &str) -> Result<Self, BrowserError> {
        // Cut the engine name before the first ':' (name:port) or '@'
        // (name@binary[:port]) whichever comes first.
        let cut = spec.find([':', '@']);
        let (name, rest) = match cut {
            Some(index) => (spec[..index].to_ascii_lowercase(), Some(&spec[index + 1..])),
            None => (spec.to_ascii_lowercase(), None),
        };
        match name.as_str() {
            "chromium" | "chromedriver" => {
                let port = parse_port(rest, "chromium")?.unwrap_or(CHROMEDRIVER_PORT);
                Ok(Self::Chromedriver(port))
            }
            "firefox" | "geckodriver" => {
                let port = parse_port(rest, "firefox")?.unwrap_or(GECKODRIVER_PORT);
                Ok(Self::Geckodriver(port))
            }
            "ladybird" => {
                // Ladybird requires a binary path; accepts
                // `ladybird@/abs/path:port` (port optional, 9222 by default).
                let (binary, port) = parse_binary_and_port(rest, LADYBIRD_PORT)?;
                Ok(Self::Ladybird { binary, port })
            }
            other => Err(BrowserError::Session(format!(
                "unknown browser engine: {other}"
            ))),
        }
    }

    /// The loopback WebDriver base URL this engine is served on.
    #[must_use]
    pub fn webdriver_endpoint(&self) -> String {
        let port = match self {
            Self::Chromedriver(p) | Self::Geckodriver(p) => *p,
            Self::Ladybird { port, .. } => *port,
        };
        format!("http://127.0.0.1:{port}")
    }

    /// `(binary, args)` to launch the engine's WebDriver service with
    /// a loopback listener and (for Ladybird) headless rendering.
    ///
    /// # Consumer contract (no shell)
    /// The return value is a *program plus argument vector, and nothing
    /// else*. When a consumer of this crate lands, it must execute this pair
    /// exclusively through [`std::process::Command`]
    /// (`Command::new(binary).args(args)`): never by interpolating it into a
    /// shell (`sh -c`, `bash -c`, `cmd /C`), never by joining the args back
    /// into one shell-parsed string, and never by running the binary through
    /// a shell wrapper. Binary paths and args must reach the child process
    /// via the OS argv array so no shell metacharacter can be smuggled.
    #[must_use]
    pub fn launch_command(&self) -> (String, Vec<String>) {
        match self {
            Self::Chromedriver(port) => {
                ("chromedriver".to_string(), vec![format!("--port={port}")])
            }
            Self::Geckodriver(port) => ("geckodriver".to_string(), vec![format!("--port={port}")]),
            Self::Ladybird { binary, port } => (
                binary.clone(),
                vec![
                    "--headless".to_string(),
                    "--listen-address".to_string(),
                    "127.0.0.1".to_string(),
                    "--port".to_string(),
                    port.to_string(),
                ],
            ),
        }
    }

    /// True while the engine's WebDriver service is still coming up
    /// (the launch probe owns the retry loop; this is the deadline).
    #[must_use]
    pub fn startup_timeout_ms(&self) -> u64 {
        30_000
    }
}

/// Parse an optional `:port` fragment; `None` keeps the engine default.
fn parse_port(rest: Option<&str>, engine: &str) -> Result<Option<u16>, BrowserError> {
    if rest.is_none() {
        return Ok(None);
    }
    rest.map(str::parse::<u16>)
        .transpose()
        .map_err(|_| BrowserError::Session(format!("invalid {engine} port: {rest:?}")))
}

/// Parse `@binary[:port]` for the Ladybird engine (`@` required, port optional).
fn parse_binary_and_port(
    rest: Option<&str>,
    default_port: u16,
) -> Result<(String, u16), BrowserError> {
    let Some(rest) = rest else {
        return Err(BrowserError::Session(
            "ladybird engine requires a binary path: ladybird@/abs/path[:port]".to_string(),
        ));
    };
    match rest.split_once(':') {
        Some((binary, port)) => Ok((
            binary.to_string(),
            port.parse::<u16>()
                .map_err(|_| BrowserError::Session(format!("invalid ladybird port: {port}")))?,
        )),
        None => Ok((rest.to_string(), default_port)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chromedriver_parses_with_default_and_explicit_port() {
        assert_eq!(
            BrowserEngine::parse("chromium").unwrap_or(BrowserEngine::Geckodriver(0)),
            BrowserEngine::Chromedriver(9515)
        );
        assert_eq!(
            BrowserEngine::parse("chromedriver:7000").unwrap_or(BrowserEngine::Geckodriver(0)),
            BrowserEngine::Chromedriver(7000)
        );
    }

    #[test]
    fn ladybird_parses_binary_path_and_default_port() {
        assert_eq!(
            BrowserEngine::parse("ladybird@/opt/ladybird/bin/ladybird-driver")
                .unwrap_or(BrowserEngine::Geckodriver(0)),
            BrowserEngine::Ladybird {
                binary: "/opt/ladybird/bin/ladybird-driver".to_string(),
                port: 9222,
            }
        );
        assert_eq!(
            BrowserEngine::parse("ladybird@/opt/driver:9333")
                .unwrap_or(BrowserEngine::Geckodriver(0)),
            BrowserEngine::Ladybird {
                binary: "/opt/driver".to_string(),
                port: 9333,
            }
        );
    }

    #[test]
    fn launch_commands_match_engine_wire_requirements() {
        // Ladybird per upstream docs: headless + loopback listener + port.
        let (binary, args) = BrowserEngine::parse("ladybird@/opt/driver:9333")
            .unwrap_or(BrowserEngine::Geckodriver(0))
            .launch_command();
        assert_eq!(binary, "/opt/driver");
        assert_eq!(args[0], "--headless");
        assert_eq!(args[1], "--listen-address");
        assert_eq!(args[2], "127.0.0.1");
        assert_eq!(args[3], "--port");
        assert_eq!(args[4], "9333");
        // Chromedriver: single --port flag on the standard port.
        let (_, args) = BrowserEngine::default().launch_command();
        assert_eq!(args, vec!["--port=9515".to_string()]);
    }

    #[test]
    fn endpoints_map_to_the_right_ports() {
        assert_eq!(
            BrowserEngine::parse("firefox")
                .unwrap_or(BrowserEngine::Chromedriver(0))
                .webdriver_endpoint(),
            "http://127.0.0.1:4444"
        );
        assert_eq!(
            BrowserEngine::parse("ladybird@/opt/driver")
                .unwrap_or(BrowserEngine::Chromedriver(0))
                .webdriver_endpoint(),
            "http://127.0.0.1:9222"
        );
    }

    #[test]
    fn unknown_engines_fail_closed() {
        assert!(BrowserEngine::parse("webkit").is_err());
        assert!(BrowserEngine::parse("ladybird").is_err(), "binary required");
        assert!(BrowserEngine::parse("chromium:notaport").is_err());
    }

    /// H3(c) battery pin: non-numeric ports fail typed, and a
    /// `@binary:port` spec with a broken port fails on the port while the
    /// binary stays in play — nothing is silently dropped or defaulted over.
    #[test]
    fn battery_non_numeric_ports_fail_closed_keeping_the_binary() {
        let error = BrowserEngine::parse("chromium:notaport")
            .expect_err("a non-numeric port must fail closed");
        assert!(
            matches!(error, BrowserError::Session(_)),
            "typed config failure, got {error:?}"
        );
        assert!(
            error.to_string().contains("port"),
            "the failure must name the port, got {error}"
        );

        let error = BrowserEngine::parse("ladybird@/a:b:c")
            .expect_err("a binary:port spec with a malformed port must fail closed");
        assert!(
            matches!(error, BrowserError::Session(_)),
            "typed config failure, got {error:?}"
        );
        assert!(
            error.to_string().contains("port"),
            "the binary is kept; the failure must be about the port, got {error}"
        );

        // The valid sibling still parses, pinning that both fragments are
        // honored when well-formed (binary + explicit port).
        assert_eq!(
            BrowserEngine::parse("ladybird@/a:7000").unwrap_or(BrowserEngine::Geckodriver(0)),
            BrowserEngine::Ladybird {
                binary: "/a".to_string(),
                port: 7000,
            }
        );
    }
}
