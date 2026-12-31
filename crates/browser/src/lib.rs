//! theligi-browser: WebDriver abstraction.
//!
//! Every WebDriver HTTP call is bounded by the documented deadlines
//! ([`HTTP_CONNECT_TIMEOUT`], [`HTTP_TOTAL_TIMEOUT`]): a hung driver fails
//! typed instead of blocking the single Rust runtime forever.

pub mod engine;

pub use engine::BrowserEngine;
use std::time::Duration;

use thiserror::Error;

/// Errors returned by browser automation.
#[derive(Error, Debug)]
pub enum BrowserError {
    #[error("WebDriver session error: {0}")]
    Session(String),
    #[error("navigation error: {0}")]
    Navigation(String),
    #[error("webdriver command error: {0}")]
    Command(String),
    #[error("webdriver response was invalid: {0}")]
    Protocol(String),
}

pub type Result<T> = std::result::Result<T, BrowserError>;

/// TCP connect deadline for every WebDriver HTTP request.
///
/// A real driver lives on loopback, so 10s is generous; anything slower means
/// a stalled driver process, which must surface as a typed [`BrowserError`]
/// rather than blocking the single Rust runtime.
pub const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Hard total deadline (connect plus full request/response) for any single
/// WebDriver HTTP call, session launch included.
///
/// Chosen above the slowest legitimate page render plus screenshot
/// round-trip; a hung or wedged driver is reported as a typed error at this
/// bound instead of hanging the caller forever.
pub const HTTP_TOTAL_TIMEOUT: Duration = Duration::from_secs(30);

/// Abstraction over a WebDriver provider.
#[async_trait::async_trait]
pub trait BrowserProvider {
    /// Open a page and return the rendered HTML.
    ///
    /// Contract: fail closed. A malformed page-source reply (missing or
    /// non-string `value` member) is a typed [`BrowserError::Protocol`],
    /// never a fabricated empty page.
    async fn open(&self, url: &str) -> Result<String>;
    async fn click(&self, selector: &str) -> Result<()>;
    async fn type_text(&self, selector: &str, text: &str) -> Result<()>;
    async fn screenshot(&self) -> Result<Vec<u8>>;
    /// Closes the session, deleting it on the driver.
    ///
    /// Contract: the session identity stays live until the driver has
    /// confirmed the delete. When the transport fails, or the driver rejects
    /// the request, a typed error is returned while the session remains
    /// open, so a plain `close()` retry can still clean it up.
    async fn close(&self) -> Result<()>;
}

/// No-op browser provider used as a placeholder.
pub struct NoopBrowser;

#[async_trait::async_trait]
impl BrowserProvider for NoopBrowser {
    async fn open(&self, url: &str) -> Result<String> {
        Err(BrowserError::Session(format!(
            "noop browser cannot open {url}"
        )))
    }
    async fn click(&self, _: &str) -> Result<()> {
        Err(BrowserError::Session("noop browser is unavailable".into()))
    }
    async fn type_text(&self, _: &str, _: &str) -> Result<()> {
        Err(BrowserError::Session("noop browser is unavailable".into()))
    }
    async fn screenshot(&self) -> Result<Vec<u8>> {
        Err(BrowserError::Session("noop browser is unavailable".into()))
    }
    async fn close(&self) -> Result<()> {
        Ok(())
    }
}

/// Minimal Rust-native WebDriver client. The wire protocol is kept private to
/// this crate, and every HTTP call is bounded by connect/total deadlines
/// (defaulting to [`HTTP_CONNECT_TIMEOUT`] / [`HTTP_TOTAL_TIMEOUT`]) so a hung
/// driver fails typed instead of blocking forever.
pub struct WebDriverSession {
    client: reqwest::Client,
    endpoint: String,
    session_id: tokio::sync::Mutex<Option<String>>,
}

impl WebDriverSession {
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            client: build_http_client(HTTP_CONNECT_TIMEOUT, HTTP_TOTAL_TIMEOUT),
            endpoint: endpoint.into().trim_end_matches('/').to_string(),
            session_id: tokio::sync::Mutex::new(None),
        }
    }

    /// Overrides the documented HTTP deadlines, for hosts whose driver needs
    /// tighter or looser bounds than [`HTTP_CONNECT_TIMEOUT`] /
    /// [`HTTP_TOTAL_TIMEOUT`].
    #[must_use]
    pub fn with_timeouts(mut self, connect: Duration, total: Duration) -> Self {
        self.client = build_http_client(connect, total);
        self
    }
    pub async fn launch(&self) -> Result<()> {
        let response = self
            .client
            .post(format!("{}/session", self.endpoint))
            .json(&serde_json::json!({"capabilities":{"alwaysMatch":{}}}))
            .send()
            .await
            .map_err(|e| {
                BrowserError::Session(transport_failure("WebDriver session launch", &e))
            })?;
        let value: serde_json::Value = response
            .json()
            .await
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let id = value["sessionId"]
            .as_str()
            .or_else(|| value["value"]["sessionId"].as_str())
            .ok_or_else(|| BrowserError::Protocol("missing session id".into()))?;
        *self.session_id.lock().await = Some(id.to_string());
        Ok(())
    }
    async fn command(
        &self,
        method: reqwest::Method,
        path: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let id = self
            .session_id
            .lock()
            .await
            .clone()
            .ok_or_else(|| BrowserError::Session("WebDriver session is not launched".into()))?;
        let what = format!("{method} {path}");
        let response = self
            .client
            .request(method, format!("{}/session/{}/{}", self.endpoint, id, path))
            .json(&body)
            .send()
            .await
            .map_err(|e| BrowserError::Command(transport_failure(&what, &e)))?;
        if !response.status().is_success() {
            return Err(BrowserError::Command(response.status().to_string()));
        }
        response
            .json()
            .await
            .map_err(|e| BrowserError::Protocol(e.to_string()))
    }
}

/// Builds the crate-internal HTTP client with hard connect and total
/// deadlines, so a hung driver produces a typed error instead of an
/// unbounded block. Construction with these fixed knob values cannot fail.
fn build_http_client(connect: Duration, total: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(connect)
        .timeout(total)
        .build()
        .expect("WebDriver HTTP client with fixed deadlines is always constructible")
}

/// Renders a transport failure as a typed error detail, calling out deadline
/// expiry (`reqwest` timeout) so a hung driver reads as a timeout rather than
/// a connection crash.
fn transport_failure(what: &str, error: &reqwest::Error) -> String {
    if error.is_timeout() {
        format!("{what} did not answer within its HTTP deadline: {error}")
    } else {
        format!("{what} transport failure: {error}")
    }
}

/// Name of a decoded JSON value's type, for fail-closed protocol diagnostics.
fn json_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

#[async_trait::async_trait]
impl BrowserProvider for WebDriverSession {
    /// Opens `url`, then returns the rendered page source.
    ///
    /// Fails closed: a page-source reply whose `value` member is missing or
    /// not a JSON string is a [`BrowserError::Protocol`], never an `Ok("")`
    /// fabricated empty page.
    async fn open(&self, url: &str) -> Result<String> {
        self.command(reqwest::Method::POST, "url", serde_json::json!({"url":url}))
            .await?;
        let reply = self
            .command(reqwest::Method::GET, "source", serde_json::json!({}))
            .await?;
        let value = reply.get("value").ok_or_else(|| {
            BrowserError::Protocol("page source reply is missing the `value` member".into())
        })?;
        value.as_str().map(str::to_string).ok_or_else(|| {
            BrowserError::Protocol(format!(
                "page source `value` must be a string, found {}",
                json_type_name(value)
            ))
        })
    }
    async fn click(&self, selector: &str) -> Result<()> {
        let element = self
            .command(
                reqwest::Method::POST,
                "element",
                serde_json::json!({"using":"css selector","value":selector}),
            )
            .await?["value"]["element-6066-11e4-a52e-4f735466cecf"]
            .as_str()
            .ok_or_else(|| BrowserError::Protocol("missing element id".into()))?
            .to_string();
        self.command(
            reqwest::Method::POST,
            &format!("element/{element}/click"),
            serde_json::json!({}),
        )
        .await
        .map(|_| ())
    }
    async fn type_text(&self, selector: &str, text: &str) -> Result<()> {
        let element = self
            .command(
                reqwest::Method::POST,
                "element",
                serde_json::json!({"using":"css selector","value":selector}),
            )
            .await?["value"]["element-6066-11e4-a52e-4f735466cecf"]
            .as_str()
            .ok_or_else(|| BrowserError::Protocol("missing element id".into()))?
            .to_string();
        self.command(reqwest::Method::POST, &format!("element/{element}/value"), serde_json::json!({"text":text,"value":text.chars().map(|c| c.to_string()).collect::<Vec<_>>()})).await.map(|_| ())
    }
    async fn screenshot(&self) -> Result<Vec<u8>> {
        let value = self
            .command(reqwest::Method::GET, "screenshot", serde_json::json!({}))
            .await?;
        // Fail-closed, mirroring `open()`: a screenshot reply whose `value`
        // is missing or non-string is a protocol violation, never a
        // fabricated empty image.
        let encoded = value["value"].as_str().ok_or_else(|| {
            BrowserError::Protocol(format!(
                "screenshot reply `value` must be a string, found {}",
                if value["value"].is_null() {
                    "null"
                } else if value["value"].is_object() {
                    "object"
                } else if value["value"].is_array() {
                    "array"
                } else if value["value"].is_boolean() {
                    "boolean"
                } else if value["value"].is_number() {
                    "number"
                } else {
                    "non-string"
                }
            ))
        })?;
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
            .map_err(|e| BrowserError::Protocol(e.to_string()))
    }
    /// Deletes the session on the driver.
    ///
    /// # Retry contract
    /// The session id is retained until the `DELETE /session/{id}` request is
    /// *confirmed* (transport success plus a 2xx status). On a transport
    /// failure, or a rejected delete, this returns a typed
    /// [`BrowserError::Command`] while keeping the id, so a plain `close()`
    /// retry can still delete the driver-side session. Only a confirmed
    /// delete clears the id; further `close()` calls are then no-ops.
    async fn close(&self) -> Result<()> {
        let mut id = self.session_id.lock().await;
        let Some(session) = id.as_ref().cloned() else {
            return Ok(());
        };
        let response = self
            .client
            .delete(format!("{}/session/{session}", self.endpoint))
            .send()
            .await
            .map_err(|e| {
                BrowserError::Command(format!(
                    "{}; session id retained for retry",
                    transport_failure(&format!("session delete for {session}"), &e)
                ))
            })?;
        if !response.status().is_success() {
            return Err(BrowserError::Command(format!(
                "session delete for {session} was rejected with HTTP {}; session id retained for retry",
                response.status()
            )));
        }
        *id = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{BrowserProvider, WebDriverSession};

    #[tokio::test]
    async fn webdriver_smoke_journey_when_driver_is_available() {
        let session = WebDriverSession::new("http://127.0.0.1:9515");
        session.launch().await.expect("driver must be available");
        let source = session
            .open("data:text/html,<button id='go'>Go</button><input id='name'>")
            .await
            .expect("page should load");
        assert!(source.contains("go"));
        session
            .type_text("#name", "ready")
            .await
            .expect("input should work");
        session.click("#go").await.expect("button should work");
        assert!(
            !session
                .screenshot()
                .await
                .expect("screenshot should work")
                .is_empty()
        );
        session.close().await.expect("session should close");
    }
}

/// Battery pins for purple-team finding H3, hermetic by construction: every
/// test drives [`WebDriverSession`] against a scripted loopback
/// [`std::net::TcpListener`] fixture — no real driver, no egress, no shell.
#[cfg(test)]
mod battery {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::{BrowserError, BrowserProvider, WebDriverSession};

    /// Scripted reply for one observed request: `(HTTP status, JSON body)`.
    type Reply = (u16, String);
    /// Fixture script: given `(method, path)`, decide the reply.
    type Script = Arc<dyn Fn(&str, &str) -> Reply + Send + Sync>;
    /// `METHOD path` lines observed by the fixture.
    type RequestLog = Arc<Mutex<Vec<String>>>;

    /// Starts the scripted fixture on an ephemeral loopback port. Every
    /// request is answered from `script`, and every connection is then closed.
    fn start_fixture(script: Script) -> (SocketAddr, RequestLog) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("fixture binds loopback");
        let addr = listener.local_addr().expect("fixture knows its port");
        let log: RequestLog = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&log);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let Some((method, path)) = read_request(&mut stream) else {
                    continue;
                };
                observed
                    .lock()
                    .expect("fixture log is not poisoned")
                    .push(format!("{method} {path}"));
                let (status, body) = script(&method, &path);
                let reason = if (200..400).contains(&status) {
                    "OK"
                } else {
                    "Error"
                };
                let reply = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        (addr, log)
    }

    /// Script for the launch + navigate + page-source slice of the protocol,
    /// answering `/source` with the literal `source_body`.
    fn standard_script(source_body: &'static str) -> Script {
        Arc::new(move |method, path| match (method, path) {
            ("POST", "/session") => (
                200,
                r#"{"value":{"sessionId":"h3-fixture","capabilities":{}}}"#.to_owned(),
            ),
            ("POST", "/session/h3-fixture/url") => (200, r#"{"value":null}"#.to_owned()),
            ("GET", "/session/h3-fixture/source") => (200, source_body.to_owned()),
            _ => (
                404,
                r#"{"value":{"error":"unexpected request"}}"#.to_owned(),
            ),
        })
    }

    /// Reads one HTTP/1.1 request (request line, headers, body) from a raw
    /// socket without buffering past the end; `(method, path)` or `None` on a
    /// truncated request.
    fn read_request(stream: &mut TcpStream) -> Option<(String, String)> {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            match stream.read(&mut byte) {
                Ok(1) => head.push(byte[0]),
                _ => return None,
            }
        }
        let head = String::from_utf8_lossy(&head);
        let mut lines = head.split("\r\n");
        let request = lines.next()?;
        let mut parts = request.split_whitespace();
        let method = parts.next()?.to_string();
        let path = parts.next()?.to_string();
        let mut content_length = 0usize;
        for header in lines {
            let Some((name, value)) = header.split_once(':') else {
                continue;
            };
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().ok()?;
            }
        }
        let mut body = vec![0u8; content_length];
        stream.read_exact(&mut body).ok()?;
        Some((method, path))
    }

    /// H3(a): a `/source` reply whose `value` is a JSON object (not a string)
    /// must fail closed as [`BrowserError::Protocol`], never surface as
    /// `Ok("")`.
    #[tokio::test]
    async fn open_rejects_non_string_source_value() {
        let (addr, log) = start_fixture(standard_script(r#"{"value":{}}"#));
        let session = WebDriverSession::new(format!("http://{addr}"));
        session
            .launch()
            .await
            .expect("fixture launch is scripted to succeed");

        let error = session
            .open("data:text/html,<title>H3</title>")
            .await
            .expect_err("a non-string /source value must fail closed");
        assert!(
            matches!(error, BrowserError::Protocol(_)),
            "typed protocol failure, got {error:?}"
        );
        assert!(
            log.lock()
                .expect("fixture log is not poisoned")
                .iter()
                .any(|line| line == "GET /session/h3-fixture/source"),
            "fixture must have served the /source probe"
        );
    }

    /// H3(a) companion pin: a well-formed string `value` keeps working, so the
    /// fail-closed tightening did not narrow the happy path.
    #[tokio::test]
    async fn open_returns_the_string_source_value() {
        let (addr, log) = start_fixture(standard_script(
            r#"{"value":"<html><body>ok</body></html>"}"#,
        ));
        let session = WebDriverSession::new(format!("http://{addr}"));
        session
            .launch()
            .await
            .expect("fixture launch is scripted to succeed");

        let source = session
            .open("data:text/html,<title>H3</title>")
            .await
            .expect("a string page-source value keeps working");
        assert_eq!(source, "<html><body>ok</body></html>");
        assert!(
            log.lock()
                .expect("fixture log is not poisoned")
                .iter()
                .any(|line| line == "GET /session/h3-fixture/source"),
            "fixture must have served the /source probe"
        );
    }

    /// H3(b): `DELETE /session/{id}` answered 500 must return a typed error
    /// while the session id survives; a retry then re-targets the retained id
    /// and its success removes it (both steps asserted).
    #[tokio::test]
    async fn close_failure_keeps_the_session_id_until_the_delete_is_confirmed() {
        let deletes = Arc::new(AtomicUsize::new(0));
        let scripted = Arc::clone(&deletes);
        let script: Script = Arc::new(move |method, path| match (method, path) {
            ("POST", "/session") => (
                200,
                r#"{"value":{"sessionId":"h3-session","capabilities":{}}}"#.to_owned(),
            ),
            ("DELETE", "/session/h3-session") => {
                // First delete is rejected by the driver, the retry succeeds.
                if scripted.fetch_add(1, Ordering::SeqCst) == 0 {
                    (500, r#"{"value":{"error":"delete rejected"}}"#.to_owned())
                } else {
                    (200, r#"{"value":null}"#.to_owned())
                }
            }
            _ => (
                404,
                r#"{"value":{"error":"unexpected request"}}"#.to_owned(),
            ),
        });
        let (addr, log) = start_fixture(script);
        let session = WebDriverSession::new(format!("http://{addr}"));
        session
            .launch()
            .await
            .expect("fixture launch is scripted to succeed");

        // Step 1: the rejected delete fails typed, carrying the retained id,
        // and the id itself survives the failure.
        let error = session
            .close()
            .await
            .expect_err("a rejected delete must fail typed");
        assert!(
            matches!(error, BrowserError::Command(_)),
            "typed command failure, got {error:?}"
        );
        assert!(
            error.to_string().contains("h3-session"),
            "the error names the session id for operators: {error}"
        );
        assert_eq!(
            deletes.load(Ordering::SeqCst),
            1,
            "exactly one delete attempt so far"
        );

        // Step 2: the retry re-targets the retained id; its success removes it.
        session
            .close()
            .await
            .expect("the retry after a rejection must delete and clear");
        let deletes_sent = log
            .lock()
            .expect("fixture log is not poisoned")
            .iter()
            .filter(|line| line.starts_with("DELETE /session/h3-session"))
            .count();
        assert_eq!(
            deletes_sent, 2,
            "both deletes must reach the same retained id"
        );

        // Post-confirmation `close` is a no-op: the id was removed, so no
        // third DELETE may ever reach the driver.
        session
            .close()
            .await
            .expect("a confirmed delete cleared the id; retry is a no-op");
        assert_eq!(
            deletes.load(Ordering::SeqCst),
            2,
            "a post-confirmation close must not re-delete"
        );
    }

    /// H3: a driver that accepts and never answers must produce a typed error
    /// on the configured total deadline — never an unbounded hang.
    #[tokio::test]
    async fn hung_driver_fails_typed_on_the_deadline() {
        let addr = start_hung_fixture();
        let started = Instant::now();
        let session = WebDriverSession::new(format!("http://{addr}"))
            .with_timeouts(Duration::from_millis(200), Duration::from_millis(500));
        let error = session
            .launch()
            .await
            .expect_err("a hung driver must fail typed, not block forever");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(10),
            "the deadline governs; launch dragged for {elapsed:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(400),
            "the launch waited for its total deadline, not less ({elapsed:?})"
        );
        assert!(
            matches!(error, BrowserError::Session(_)),
            "typed, got {error:?}"
        );
    }

    /// Loopback acceptor that reads each request and then never responds —
    /// the wire-level shape of a hung driver.
    fn start_hung_fixture() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").expect("fixture binds loopback");
        let addr = listener.local_addr().expect("fixture knows its port");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                // Consume the request so the client never sees a mid-exchange
                // socket error, then simply hold the connection open.
                let _ = read_request(&mut stream);
                std::thread::sleep(Duration::from_secs(120));
            }
        });
        addr
    }
}
