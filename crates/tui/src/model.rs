//! Native Rust model adapters for interactive drafting.

use crate::{ModelPort, TuiError};
use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelProvider {
    OpenAi,
    Anthropic,
    Ollama,
}

impl ModelProvider {
    #[must_use]
    pub fn default_model(self) -> &'static str {
        match self {
            Self::OpenAi => "gpt-4o-mini",
            Self::Anthropic => "claude-3-5-sonnet-latest",
            Self::Ollama => "llama3.2",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionRequest {
    pub provider: ModelProvider,
    pub model: String,
    pub prompt: String,
}

#[derive(Debug, Clone)]
pub struct HttpModel {
    client: Client,
    pub provider: ModelProvider,
    pub model: String,
    pub base_url: String,
}

impl HttpModel {
    #[must_use]
    pub fn from_environment(provider: ModelProvider) -> Self {
        let variable = match provider {
            ModelProvider::OpenAi => "THELIGI_OPENAI_BASE_URL",
            ModelProvider::Anthropic => "THELIGI_ANTHROPIC_BASE_URL",
            ModelProvider::Ollama => "THELIGI_OLLAMA_BASE_URL",
        };
        let default_url = match provider {
            ModelProvider::OpenAi => "https://api.openai.com/v1",
            ModelProvider::Anthropic => "https://api.anthropic.com/v1",
            ModelProvider::Ollama => "http://127.0.0.1:11434",
        };
        Self {
            client: Client::new(),
            provider,
            model: provider.default_model().to_string(),
            base_url: std::env::var(variable).unwrap_or_else(|_| default_url.to_string()),
        }
    }
}

#[async_trait]
impl ModelPort for HttpModel {
    async fn complete(&self, request: CompletionRequest) -> Result<String, TuiError> {
        let (url, body) = match self.provider {
            ModelProvider::OpenAi => (
                format!("{}/chat/completions", self.base_url.trim_end_matches('/')),
                json!({"model": request.model, "messages": [{"role": "user", "content": request.prompt}]}),
            ),
            ModelProvider::Anthropic => (
                format!("{}/messages", self.base_url.trim_end_matches('/')),
                json!({"model": request.model, "max_tokens": 2048, "messages": [{"role": "user", "content": request.prompt}]}),
            ),
            ModelProvider::Ollama => (
                format!("{}/api/generate", self.base_url.trim_end_matches('/')),
                json!({"model": request.model, "prompt": request.prompt, "stream": false}),
            ),
        };
        let mut builder = self.client.post(url).json(&body);
        if self.provider == ModelProvider::OpenAi {
            builder = builder.bearer_auth(std::env::var("OPENAI_API_KEY").map_err(|_| {
                TuiError::Application("OPENAI_API_KEY is required for OpenAI".into())
            })?);
        } else if self.provider == ModelProvider::Anthropic {
            builder = builder.header(
                "x-api-key",
                std::env::var("ANTHROPIC_API_KEY").map_err(|_| {
                    TuiError::Application("ANTHROPIC_API_KEY is required for Anthropic".into())
                })?,
            );
            builder = builder.header("anthropic-version", "2023-06-01");
        }
        let response = builder
            .send()
            .await
            .map_err(|error| TuiError::Application(format!("model request failed: {error}")))?;
        let status = response.status();
        let value: serde_json::Value = response
            .json()
            .await
            .map_err(|error| TuiError::Application(format!("model response invalid: {error}")))?;
        if !status.is_success() {
            return Err(TuiError::Application(format!(
                "model request rejected: {status}"
            )));
        }
        let text = match self.provider {
            ModelProvider::OpenAi => value["choices"][0]["message"]["content"].as_str(),
            ModelProvider::Anthropic => value["content"][0]["text"].as_str(),
            ModelProvider::Ollama => value["response"].as_str(),
        };
        text.map(str::to_owned)
            .ok_or_else(|| TuiError::Application("model response contained no text".into()))
    }
}

pub struct UnavailableModel;

#[async_trait]
impl ModelPort for UnavailableModel {
    async fn complete(&self, _request: CompletionRequest) -> Result<String, TuiError> {
        Err(TuiError::Application("no model adapter configured".into()))
    }
}

pub struct ProviderRouter {
    openai: HttpModel,
    anthropic: HttpModel,
    ollama: HttpModel,
}

impl ProviderRouter {
    #[must_use]
    pub fn from_environment() -> Self {
        Self {
            openai: HttpModel::from_environment(ModelProvider::OpenAi),
            anthropic: HttpModel::from_environment(ModelProvider::Anthropic),
            ollama: HttpModel::from_environment(ModelProvider::Ollama),
        }
    }
}

#[async_trait]
impl ModelPort for ProviderRouter {
    async fn complete(&self, request: CompletionRequest) -> Result<String, TuiError> {
        match request.provider {
            ModelProvider::OpenAi => self.openai.complete(request).await,
            ModelProvider::Anthropic => self.anthropic.complete(request).await,
            ModelProvider::Ollama => self.ollama.complete(request).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_defaults_are_local_or_explicit() {
        assert_eq!(ModelProvider::Ollama.default_model(), "llama3.2");
        assert!(
            HttpModel::from_environment(ModelProvider::Ollama)
                .base_url
                .starts_with("http://127.0.0.1")
        );
    }
}
