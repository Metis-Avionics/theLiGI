//! Versioned messages shared by in-process and WebSocket application ports.

use crate::{CommandPreview, CommandResult, UiCommand, UiSnapshot};
use serde::{Deserialize, Serialize};

/// Protocol schema version for TUI application messages.
pub const SCHEMA_VERSION: &str = "1.0.0";

/// Correlated client-to-application message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientEnvelope {
    pub schema_version: String,
    pub correlation_id: String,
    pub causation_id: Option<String>,
    pub idempotency_key: Option<String>,
    pub message: ClientMessage,
}

/// Client request sent by the TUI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ClientMessage {
    Snapshot,
    Preview(UiCommand),
    Confirm(CommandPreview),
}

/// Correlated application-to-TUI message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerEnvelope {
    pub schema_version: String,
    pub correlation_id: String,
    pub causation_id: Option<String>,
    pub message: ServerMessage,
}

/// Server response or event sent to the TUI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ServerMessage {
    Snapshot(UiSnapshot),
    Preview(CommandPreview),
    CommandResult(CommandResult),
    Event { name: String, detail: String },
    Error { code: String, detail: String },
}
