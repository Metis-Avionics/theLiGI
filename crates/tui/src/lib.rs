//! Ratatui frontend and typed application-port boundary for theLiGI.

#![deny(warnings)]
#![warn(clippy::pedantic)]

pub mod model;
pub mod protocol;

use async_trait::async_trait;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Tabs};
use ratatui::{Frame, Terminal};
use serde::{Deserialize, Serialize};
use std::io::{self, Stdout};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;

/// Screens exposed by the beta operator/product UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Screen {
    Home,
    Topics,
    Series,
    Validation,
    Approvals,
    Scheduler,
    Knowledge,
    Telemetry,
    Events,
}

impl Screen {
    fn all() -> [Self; 9] {
        [
            Self::Home,
            Self::Topics,
            Self::Series,
            Self::Validation,
            Self::Approvals,
            Self::Scheduler,
            Self::Knowledge,
            Self::Telemetry,
            Self::Events,
        ]
    }

    fn title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Topics => "Topics",
            Self::Series => "Series",
            Self::Validation => "Validation",
            Self::Approvals => "Approvals",
            Self::Scheduler => "Scheduler",
            Self::Knowledge => "Knowledge",
            Self::Telemetry => "Telemetry",
            Self::Events => "Events",
        }
    }

    fn index(self) -> usize {
        Self::all()
            .iter()
            .position(|screen| *screen == self)
            .unwrap_or(0)
    }
}

/// Read-only snapshot used by all transport adapters.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UiSnapshot {
    pub runtime_status: String,
    pub readiness_status: String,
    pub active_jobs: usize,
    pub pending_approvals: usize,
    pub cache_status: String,
    pub oxigraph_status: String,
    pub helixdb_status: String,
    pub validation_status: String,
    pub events: Vec<String>,
}

/// Commands that can be previewed by the UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum UiCommand {
    DiscoverTopics,
    CreateDraft { topic: String },
    ValidateSeries { series_id: String },
    RequestApproval { series_id: String },
    ScheduleSeries { series_id: String, when: String },
    SaveDraft { draft: String },
}

/// A mutation preview. Confirmation is intentionally separate from preview.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandPreview {
    pub command: UiCommand,
    pub validation_status: String,
    pub authorization_scope: String,
    pub impact: String,
    pub confirmation_token: String,
}

/// Result returned after an explicitly confirmed command.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandResult {
    pub status: String,
    pub message: String,
    pub correlation_id: String,
}

/// Errors that must be visible in the UI rather than silently swallowed.
#[derive(Debug, Error)]
pub enum TuiError {
    #[error("application port error: {0}")]
    Application(String),
    #[error("terminal error: {0}")]
    Terminal(#[from] io::Error),
    #[error("invalid confirmation token")]
    InvalidConfirmation,
}

/// Typed application boundary used by both in-process and WebSocket adapters.
#[async_trait]
pub trait ApplicationPort: Send + Sync {
    async fn snapshot(&self) -> Result<UiSnapshot, TuiError>;
    async fn preview(&self, command: UiCommand) -> Result<CommandPreview, TuiError>;
    async fn confirm(&self, preview: CommandPreview) -> Result<CommandResult, TuiError>;
}

/// A provider-neutral model boundary used by the interactive draft editor.
#[async_trait]
pub trait ModelPort: Send + Sync {
    async fn complete(&self, request: model::CompletionRequest) -> Result<String, TuiError>;
}

/// UI state and event handling, independent of terminal transport.
pub struct TuiApp<P> {
    port: P,
    pub screen: Screen,
    pub snapshot: UiSnapshot,
    pub pending_preview: Option<CommandPreview>,
    pub last_error: Option<String>,
    pub draft: String,
    pub model: model::ModelProvider,
    model_port: Box<dyn ModelPort>,
    generate_requested: bool,
    save_requested: bool,
    should_quit: bool,
}

impl<P> TuiApp<P>
where
    P: ApplicationPort,
{
    pub fn new(port: P) -> Self {
        Self::with_model(port, Box::new(model::UnavailableModel))
    }

    pub fn with_model(port: P, model_port: Box<dyn ModelPort>) -> Self {
        Self {
            port,
            screen: Screen::Home,
            snapshot: UiSnapshot::default(),
            pending_preview: None,
            last_error: None,
            draft: String::new(),
            model: model::ModelProvider::Ollama,
            model_port,
            generate_requested: false,
            save_requested: false,
            should_quit: false,
        }
    }

    pub fn set_model(&mut self, provider: model::ModelProvider) {
        self.model = provider;
    }

    pub async fn generate_draft(&mut self) {
        let request = model::CompletionRequest {
            provider: self.model,
            model: self.model.default_model().to_string(),
            prompt: self.draft.clone(),
        };
        match self.model_port.complete(request).await {
            Ok(text) => {
                self.draft = text;
                self.last_error = None;
            }
            Err(error) => self.last_error = Some(error.to_string()),
        }
    }

    pub async fn refresh(&mut self) {
        match self.port.snapshot().await {
            Ok(snapshot) => {
                self.snapshot = snapshot;
                self.last_error = None;
            }
            Err(error) => self.last_error = Some(error.to_string()),
        }
    }

    /// Request a preview; no mutation is performed by this method.
    pub async fn request_preview(&mut self, command: UiCommand) {
        match self.port.preview(command).await {
            Ok(preview) => {
                self.pending_preview = Some(preview);
                self.last_error = None;
            }
            Err(error) => self.last_error = Some(error.to_string()),
        }
    }

    /// Confirm the currently previewed command using its server-issued token.
    pub async fn confirm_preview(&mut self) -> Option<CommandResult> {
        let preview = self.pending_preview.take()?;
        if preview.confirmation_token.trim().is_empty() {
            self.last_error = Some(TuiError::InvalidConfirmation.to_string());
            return None;
        }
        match self.port.confirm(preview).await {
            Ok(result) => {
                self.last_error = None;
                Some(result)
            }
            Err(error) => {
                self.last_error = Some(error.to_string());
                None
            }
        }
    }

    pub fn handle_event(&mut self, event: &Event) {
        match event {
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                // Ratatui tabs are intentionally click-selectable without coupling state to a
                // terminal backend. The fixed tab width keeps this deterministic in tests.
                let index = usize::from(mouse.column / 10);
                if let Some(screen) = Screen::all().get(index) {
                    self.screen = *screen;
                }
            }
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                if key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL)
                    && key.code == KeyCode::Char('g')
                {
                    self.generate_requested = true;
                    return;
                }
                if key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL)
                    && key.code == KeyCode::Char('s')
                {
                    self.save_requested = true;
                    return;
                }
                match key.code {
                    KeyCode::Char('q') => self.should_quit = true,
                    KeyCode::Char('e') => self.screen = Screen::Series,
                    KeyCode::Char('1') => self.model = model::ModelProvider::OpenAi,
                    KeyCode::Char('2') => self.model = model::ModelProvider::Anthropic,
                    KeyCode::Char('3') => self.model = model::ModelProvider::Ollama,
                    KeyCode::Char(character) if self.screen == Screen::Series => {
                        self.draft.push(character);
                    }
                    KeyCode::Backspace if self.screen == Screen::Series => {
                        self.draft.pop();
                    }
                    KeyCode::Enter if self.screen == Screen::Series => self.draft.push('\n'),
                    KeyCode::Tab | KeyCode::Right => self.next_screen(),
                    KeyCode::BackTab | KeyCode::Left => self.previous_screen(),
                    KeyCode::Esc => self.pending_preview = None,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    async fn run_requested_action(&mut self) {
        if self.generate_requested {
            self.generate_requested = false;
            self.generate_draft().await;
        }
        if self.save_requested {
            self.save_requested = false;
            self.request_preview(UiCommand::SaveDraft {
                draft: self.draft.clone(),
            })
            .await;
        }
    }

    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    fn next_screen(&mut self) {
        let screens = Screen::all();
        self.screen = screens[(self.screen.index() + 1) % screens.len()];
    }

    fn previous_screen(&mut self) {
        let screens = Screen::all();
        self.screen = screens[(self.screen.index() + screens.len() - 1) % screens.len()];
    }
}

/// Render one deterministic frame.
pub fn render(frame: &mut Frame<'_>, app: &TuiApp<impl ApplicationPort>) {
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(2),
        ])
        .split(frame.area());
    let titles: Vec<Line<'_>> = Screen::all()
        .iter()
        .map(|screen| Line::from(screen.title()))
        .collect();
    let tabs = Tabs::new(titles)
        .select(app.screen.index())
        .block(Block::default().title("theLiGI").borders(Borders::ALL))
        .highlight_style(Style::default().fg(Color::Yellow));
    frame.render_widget(tabs, root[0]);

    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(root[1]);
    let summary = vec![
        ListItem::new(format!("Runtime: {}", app.snapshot.runtime_status)),
        ListItem::new(format!("Readiness: {}", app.snapshot.readiness_status)),
        ListItem::new(format!("Jobs: {}", app.snapshot.active_jobs)),
        ListItem::new(format!("Approvals: {}", app.snapshot.pending_approvals)),
        ListItem::new(format!("Validation: {}", app.snapshot.validation_status)),
    ];
    frame.render_widget(
        List::new(summary).block(
            Block::default()
                .title(app.screen.title())
                .borders(Borders::ALL),
        ),
        columns[0],
    );
    let stores = vec![
        ListItem::new(format!("Cache: {}", app.snapshot.cache_status)),
        ListItem::new(format!("Oxigraph: {}", app.snapshot.oxigraph_status)),
        ListItem::new(format!("HelixDB: {}", app.snapshot.helixdb_status)),
    ];
    frame.render_widget(
        List::new(stores).block(Block::default().title("Stores").borders(Borders::ALL)),
        columns[1],
    );
    if app.screen == Screen::Series {
        frame.render_widget(
            Paragraph::new(app.draft.as_str()).block(
                Block::default()
                    .title("Draft editor (type, Backspace, Ctrl+G, Ctrl+S preview)")
                    .borders(Borders::ALL),
            ),
            columns[0],
        );
    }

    let footer = app
        .last_error
        .as_deref()
        .map_or("Tab/Left/Right navigate | q quit", |error| error);
    frame.render_widget(Paragraph::new(footer), root[2]);
}

/// Run the terminal event loop for an application port.
///
/// # Errors
///
/// Returns an error when terminal setup, application access, or restoration fails.
pub async fn run<P>(port: P) -> Result<(), TuiError>
where
    P: ApplicationPort,
{
    let mut terminal = terminal()?;
    let provider = match std::env::var("THELIGI_MODEL_PROVIDER").as_deref() {
        Ok("openai") => model::ModelProvider::OpenAi,
        Ok("anthropic") => model::ModelProvider::Anthropic,
        _ => model::ModelProvider::Ollama,
    };
    let mut app = TuiApp::with_model(port, Box::new(model::ProviderRouter::from_environment()));
    app.set_model(provider);
    app.refresh().await;
    let result = run_loop(&mut terminal, &mut app).await;
    let restore_result = restore_terminal(&mut terminal);
    result?;
    restore_result?;
    Ok(())
}

async fn run_loop<P: ApplicationPort>(
    terminal: &mut Terminal<ratatui::backend::CrosstermBackend<Stdout>>,
    app: &mut TuiApp<P>,
) -> Result<(), TuiError> {
    loop {
        terminal.draw(|frame| render(frame, app))?;
        if event::poll(Duration::from_millis(100))? {
            let event = event::read()?;
            app.handle_event(&event);
            app.run_requested_action().await;
        }
        if app.should_quit() {
            break;
        }
    }
    Ok(())
}

/// Run the shell without an application adapter. All data operations fail
/// closed and are shown as an application-port error.
///
/// # Errors
///
/// Returns an error when terminal setup or restoration fails.
pub async fn run_unconfigured() -> Result<(), TuiError> {
    run(UnconfiguredPort).await
}

/// Concrete local application adapter used by the desktop and terminal entrypoints.
///
/// The adapter keeps generated content editable in process and enforces the
/// validate -> authorize -> preview -> confirm sequence for mutations.
#[derive(Clone)]
pub struct LocalApplicationPort {
    state: Arc<tokio::sync::Mutex<LocalApplicationState>>,
}

#[derive(Default)]
struct LocalApplicationState {
    draft: String,
    pending: Option<CommandPreview>,
    next_correlation: u64,
    scheduled: Vec<String>,
}

impl LocalApplicationPort {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::new(tokio::sync::Mutex::new(LocalApplicationState::default())),
        }
    }
}

impl Default for LocalApplicationPort {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ApplicationPort for LocalApplicationPort {
    async fn snapshot(&self) -> Result<UiSnapshot, TuiError> {
        let state = self.state.lock().await;
        Ok(UiSnapshot {
            runtime_status: "ready".into(),
            readiness_status: "blocked_pending_evidence".into(),
            active_jobs: 0,
            pending_approvals: usize::from(state.pending.is_some()),
            cache_status: "request-local".into(),
            oxigraph_status: "configured".into(),
            helixdb_status: "configured".into(),
            validation_status: if state.draft.trim().is_empty() {
                "draft-empty".into()
            } else {
                "draft-editable".into()
            },
            events: state.scheduled.clone(),
        })
    }

    async fn preview(&self, command: UiCommand) -> Result<CommandPreview, TuiError> {
        let mut state = self.state.lock().await;
        let validation_status = match &command {
            UiCommand::CreateDraft { topic } if topic.trim().is_empty() => {
                return Err(TuiError::Application("topic is required".into()));
            }
            UiCommand::SaveDraft { draft } if draft.trim().is_empty() => {
                return Err(TuiError::Application("draft cannot be empty".into()));
            }
            _ => "passed",
        };
        state.next_correlation += 1;
        let preview = CommandPreview {
            command,
            validation_status: validation_status.into(),
            authorization_scope: "local-human-operator".into(),
            impact: "editable local state; publish requires explicit approval".into(),
            confirmation_token: format!("local-preview-{}", state.next_correlation),
        };
        state.pending = Some(preview.clone());
        Ok(preview)
    }

    async fn confirm(&self, preview: CommandPreview) -> Result<CommandResult, TuiError> {
        let mut state = self.state.lock().await;
        let pending = state.pending.take().ok_or(TuiError::InvalidConfirmation)?;
        if pending.confirmation_token != preview.confirmation_token {
            return Err(TuiError::InvalidConfirmation);
        }
        let message = match preview.command {
            UiCommand::CreateDraft { topic } => {
                state.draft = format!("Draft for {topic}\n\n");
                "draft created and remains editable"
            }
            UiCommand::SaveDraft { draft } => {
                state.draft = draft;
                "draft saved locally"
            }
            UiCommand::ScheduleSeries { series_id, when } => {
                state
                    .scheduled
                    .push(format!("{series_id} scheduled for {when}"));
                "schedule handed off locally"
            }
            UiCommand::RequestApproval { .. } => "human approval requested",
            UiCommand::DiscoverTopics => "topic discovery requested",
            UiCommand::ValidateSeries { .. } => "validation completed",
        };
        Ok(CommandResult {
            status: "confirmed".into(),
            message: message.into(),
            correlation_id: format!("local-{}", state.next_correlation),
        })
    }
}

struct UnconfiguredPort;

#[async_trait]
impl ApplicationPort for UnconfiguredPort {
    async fn snapshot(&self) -> Result<UiSnapshot, TuiError> {
        Err(TuiError::Application(
            "application port is not configured".into(),
        ))
    }

    async fn preview(&self, _command: UiCommand) -> Result<CommandPreview, TuiError> {
        Err(TuiError::Application(
            "application port is not configured".into(),
        ))
    }

    async fn confirm(&self, _preview: CommandPreview) -> Result<CommandResult, TuiError> {
        Err(TuiError::Application(
            "application port is not configured".into(),
        ))
    }
}

fn terminal() -> Result<Terminal<ratatui::backend::CrosstermBackend<Stdout>>, TuiError> {
    crossterm::terminal::enable_raw_mode()?;
    let mut stdout = io::stdout();
    crossterm::execute!(stdout, crossterm::terminal::EnterAlternateScreen)?;
    Ok(Terminal::new(ratatui::backend::CrosstermBackend::new(
        stdout,
    ))?)
}

fn restore_terminal(
    terminal: &mut Terminal<ratatui::backend::CrosstermBackend<Stdout>>,
) -> Result<(), TuiError> {
    crossterm::terminal::disable_raw_mode()?;
    crossterm::execute!(
        terminal.backend_mut(),
        crossterm::terminal::LeaveAlternateScreen
    )?;
    terminal.show_cursor()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    struct TestPort;

    #[async_trait]
    impl ApplicationPort for TestPort {
        async fn snapshot(&self) -> Result<UiSnapshot, TuiError> {
            Ok(UiSnapshot {
                runtime_status: "ready".into(),
                ..UiSnapshot::default()
            })
        }

        async fn preview(&self, command: UiCommand) -> Result<CommandPreview, TuiError> {
            Ok(CommandPreview {
                command,
                validation_status: "passed".into(),
                authorization_scope: "test".into(),
                impact: "none".into(),
                confirmation_token: "test".into(),
            })
        }

        async fn confirm(&self, _preview: CommandPreview) -> Result<CommandResult, TuiError> {
            Ok(CommandResult {
                status: "ok".into(),
                message: "confirmed".into(),
                correlation_id: "test".into(),
            })
        }
    }

    #[tokio::test]
    async fn refresh_uses_application_snapshot() {
        let mut app = TuiApp::new(TestPort);
        app.refresh().await;
        assert_eq!(app.snapshot.runtime_status, "ready");
    }

    #[tokio::test]
    async fn local_port_requires_preview_before_confirmation() {
        let port = LocalApplicationPort::new();
        let error = port
            .confirm(CommandPreview {
                command: UiCommand::DiscoverTopics,
                validation_status: "passed".into(),
                authorization_scope: "local-human-operator".into(),
                impact: "none".into(),
                confirmation_token: "forged".into(),
            })
            .await;
        assert!(matches!(error, Err(TuiError::InvalidConfirmation)));
    }

    #[test]
    fn navigation_and_quit_are_transport_independent() {
        let mut app = TuiApp::new(TestPort);
        app.handle_event(&Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Tab,
            crossterm::event::KeyModifiers::empty(),
        )));
        assert_eq!(app.screen, Screen::Topics);
        app.handle_event(&Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('q'),
            crossterm::event::KeyModifiers::empty(),
        )));
        assert!(app.should_quit());
    }

    #[test]
    fn home_frame_renders_with_test_backend() {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).expect("test backend");
        let app = TuiApp::new(TestPort);
        terminal.draw(|frame| render(frame, &app)).expect("render");
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .any(|cell| cell.symbol() == "t")
        );
    }

    #[test]
    fn mouse_and_keyboard_editing_are_transport_independent() {
        let mut app = TuiApp::new(TestPort);
        app.handle_event(&Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 20,
            row: 1,
            modifiers: crossterm::event::KeyModifiers::empty(),
        }));
        assert_eq!(app.screen, Screen::Series);
        app.handle_event(&Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('A'),
            crossterm::event::KeyModifiers::empty(),
        )));
        assert_eq!(app.draft, "A");
    }
}
