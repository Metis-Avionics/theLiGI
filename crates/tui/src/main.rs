//! Standalone theLiGI TUI entrypoint.

use theligi_tui::TuiError;

#[tokio::main]
async fn main() -> Result<(), TuiError> {
    theligi_tui::run(theligi_tui::LocalApplicationPort::new()).await
}
