//! Desktop/TUI entrypoint.

/// Start the terminal UI.
pub async fn run_tui() -> Result<(), theligi_tui::TuiError> {
    theligi_tui::run_unconfigured().await
}
