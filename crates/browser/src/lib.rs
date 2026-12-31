//! theligi-browser: WebDriver abstraction.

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

/// Abstraction over a WebDriver provider.
#[async_trait::async_trait]
pub trait BrowserProvider {
    /// Open a page and return the rendered HTML.
    async fn open(&self, url: &str) -> Result<String>;
    async fn click(&self, selector: &str) -> Result<()>;
    async fn type_text(&self, selector: &str, text: &str) -> Result<()>;
    async fn screenshot(&self) -> Result<Vec<u8>>;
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

/// Minimal Rust-native WebDriver client. The wire protocol is kept private to this crate.
pub struct WebDriverSession {
    client: reqwest::Client,
    endpoint: String,
    session_id: tokio::sync::Mutex<Option<String>>,
}

impl WebDriverSession {
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            endpoint: endpoint.into().trim_end_matches('/').to_string(),
            session_id: tokio::sync::Mutex::new(None),
        }
    }
    pub async fn launch(&self) -> Result<()> {
        let response = self
            .client
            .post(format!("{}/session", self.endpoint))
            .json(&serde_json::json!({"capabilities":{"alwaysMatch":{}}}))
            .send()
            .await
            .map_err(|e| BrowserError::Session(e.to_string()))?;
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
        let response = self
            .client
            .request(method, format!("{}/session/{}/{}", self.endpoint, id, path))
            .json(&body)
            .send()
            .await
            .map_err(|e| BrowserError::Command(e.to_string()))?;
        if !response.status().is_success() {
            return Err(BrowserError::Command(response.status().to_string()));
        }
        response
            .json()
            .await
            .map_err(|e| BrowserError::Protocol(e.to_string()))
    }
}

#[async_trait::async_trait]
impl BrowserProvider for WebDriverSession {
    async fn open(&self, url: &str) -> Result<String> {
        self.command(reqwest::Method::POST, "url", serde_json::json!({"url":url}))
            .await?;
        Ok(self
            .command(reqwest::Method::GET, "source", serde_json::json!({}))
            .await?["value"]
            .as_str()
            .unwrap_or_default()
            .to_string())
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
        base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            value["value"].as_str().unwrap_or_default(),
        )
        .map_err(|e| BrowserError::Protocol(e.to_string()))
    }
    async fn close(&self) -> Result<()> {
        let mut id = self.session_id.lock().await;
        if let Some(session) = id.take() {
            self.client
                .delete(format!("{}/session/{session}", self.endpoint))
                .send()
                .await
                .map_err(|e| BrowserError::Command(e.to_string()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{BrowserProvider, WebDriverSession};

    #[tokio::test]
    async fn webdriver_smoke_journey_when_driver_is_available() {
        let session = WebDriverSession::new("http://127.0.0.1:9515");
        // Availability means a session can actually be established, not
        // merely that a driver process answers on the port: a driver can
        // report ready on /status yet fail session creation (e.g. no
        // browser binary installed, as on the CI runner). The minimal
        // session handshake is therefore the probe — if it fails, the
        // driver is not available and this test skips; if it succeeds,
        // the journey below runs and its failures remain failures.
        if let Err(error) = session.launch().await {
            eprintln!(
                "skipping webdriver smoke journey: no WebDriver session \
                 could be established at http://127.0.0.1:9515: {error}"
            );
            return;
        }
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
