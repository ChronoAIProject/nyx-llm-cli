use crate::{
    launch,
    nyx::{self, Nyx, Service, Upstream},
    state::{Store, Tool},
};
use anyhow::{Context, Result, ensure};
use crossterm::{
    cursor::Show,
    event::{
        self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use qrcode::{EcLevel, QrCode, render::unicode::Dense1x2};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
};
use std::{
    io::{self, Stdout},
    path::PathBuf,
    process::{Command, Stdio},
    rc::Rc,
};

const ACCENT: Color = Color::Cyan;

#[derive(Clone)]
enum Action {
    Tool(Tool),
    Install(Tool, bool),
    Login(Tool),
    Resume(Tool),
    Verify,
    Logout,
    Configure(Tool),
    OtherConnections(Tool),
    Providers(Tool),
    Connect(Tool, Upstream),
    OpenForm(Tool, String),
    OpenAuthorization(Tool, nyx::Challenge),
    Qr(String, Option<String>),
    Models(Tool, Rc<Service>),
    Manual(Tool, Rc<Service>),
    Select(Tool, Rc<Service>, String),
    History(Tool),
    Restore(Tool, String),
    Launch(Tool),
    Profiles(Tool),
    Backup(Tool),
    Import(Tool),
    NameImport(Tool, String),
    SaveProfile(Tool, Option<PathBuf>, String),
    Profile(Tool, String),
    ApplyProfile(Tool, String),
    LaunchProfile(Tool, String),
    Auto(Tool, bool),
    Deployment,
    SetBase(String),
    Back,
    Quit,
}

struct Item {
    title: String,
    help: String,
    action: Action,
}

enum Field {
    Model(Tool, Rc<Service>),
    Base,
    ImportPath(Tool),
    ProfileName(Tool, Option<PathBuf>),
}

struct Page {
    title: String,
    intro: String,
    items: Vec<Item>,
    selected: usize,
    input: Option<(Field, String)>,
    qr: Option<String>,
}

fn visible(text: impl AsRef<str>) -> String {
    text.as_ref()
        .chars()
        .filter(|ch| !ch.is_control())
        .collect()
}

impl Page {
    fn new(title: impl Into<String>, intro: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            intro: intro.into(),
            items: vec![],
            selected: 0,
            input: None,
            qr: None,
        }
    }
    fn item(&mut self, title: impl Into<String>, help: impl Into<String>, action: Action) {
        self.items.push(Item {
            title: title.into(),
            help: help.into(),
            action,
        });
    }
    fn form(title: &str, intro: &str, field: Field, initial: String) -> Self {
        let mut page = Self::new(title, intro);
        page.input = Some((field, initial));
        page
    }
    fn qr(address: &str, device_code: Option<&str>) -> Result<Self> {
        let image = QrCode::with_error_correction_level(address.as_bytes(), EcLevel::L)
            .context("Could not generate a QR code. Open the URL directly")?
            .render::<Dense1x2>()
            .build();
        let mut intro = format!("URL: {}", visible(address));
        if let Some(code) = device_code {
            intro.push_str(&format!("\nDevice code: {}", visible(code)));
        }
        let mut page = Self::new("Scan QR code", intro);
        page.qr = Some(image);
        page.item("Back", "Return to the authorization options.", Action::Back);
        Ok(page)
    }
    fn key(&mut self, key: KeyEvent) -> Option<Action> {
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return None;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Some(Action::Quit);
        }
        if key.code == KeyCode::Esc {
            return Some(Action::Back);
        }
        if let Some((field, value)) = &mut self.input {
            match key.code {
                KeyCode::Backspace => {
                    value.pop();
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    value.clear()
                }
                KeyCode::Char(ch)
                    if !ch.is_control()
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    value.push(ch)
                }
                KeyCode::Enter => {
                    let value = value.trim().to_owned();
                    return Some(match field {
                        Field::Base => Action::SetBase(value),
                        Field::ImportPath(tool) => Action::NameImport(*tool, value),
                        Field::ProfileName(tool, path) => {
                            Action::SaveProfile(*tool, path.clone(), value)
                        }
                        Field::Model(tool, service) => {
                            Action::Select(*tool, service.clone(), value)
                        }
                    });
                }
                _ => {}
            }
            return None;
        }
        let last = self.items.len().saturating_sub(1);
        match key.code {
            KeyCode::Char('q') => return Some(Action::Quit),
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected = self.selected.saturating_add(1).min(last)
            }
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(8),
            KeyCode::PageDown => self.selected = self.selected.saturating_add(8).min(last),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = last,
            KeyCode::Enter => {
                return self
                    .items
                    .get(self.selected)
                    .map(|item| item.action.clone());
            }
            _ => {}
        }
        None
    }
}

fn home(store: &Store) -> Page {
    let mut page = Page::new(
        "Tools",
        "Select a tool and press Enter to install or configure it.",
    );
    for tool in Tool::ALL {
        let installations = store.installations(tool);
        let help = match tool {
            Tool::Nyxid => "Manage device sign-in, your account, and the NyxID deployment URL.",
            Tool::Codex => "Install OpenAI Codex, select a model through NyxID, and launch it.",
            Tool::Claude => "Install Claude Code and launch it with an Anthropic-compatible model.",
            Tool::Agy => "Install Google Antigravity and launch it with a Google-compatible model.",
        };
        page.item(
            format!("{}  ·  {}", tool.label(), installations.status()),
            help,
            Action::Tool(tool),
        );
    }
    page
}

fn tool_page(store: &Store, tool: Tool) -> Result<Page> {
    let settings = store.settings(tool)?;
    let installations = store.installations(tool);
    let installed = installations.available();
    let model = settings.current.as_ref().map(|r| &r.selection);
    let mut intro = if tool == Tool::Nyxid {
        format!("Deployment: {}", visible(Nyx::new(store)?.base.as_str()))
    } else if let Some(selection) = model {
        format!(
            "Current model: {}  ·  {}",
            visible(&selection.name),
            visible(&selection.model)
        )
    } else {
        "Choose a NyxID model or manage this client's configuration profiles.".into()
    };
    for location in installations.locations() {
        intro.push('\n');
        intro.push_str(&location);
    }
    if installed && !installations.can_update() {
        intro.push_str("\nUse the original installer or package manager to update this tool.");
    }
    let mut page = Page::new(tool.label(), intro);
    if !installed {
        page.item(
            format!("Install {} for this user", tool.label()),
            "Install the official release for your user account so it can also be used from the terminal.",
            Action::Install(tool, false),
        );
    }
    if tool == Tool::Nyxid {
        page.item(
            "Device sign-in",
            "Get a URL and device code. You can approve the request on another device.",
            Action::Login(tool),
        );
        page.item(
            "Resume device sign-in",
            "Resume the pending sign-in after approving it in your browser.",
            Action::Resume(tool),
        );
        page.item("Check sign-in status", "Verify your credentials for this deployment.", Action::Verify);
        page.item(
            "Change deployment URL",
            "Enter your self-hosted NyxID URL. Each deployment has its own account settings.",
            Action::Deployment,
        );
        page.item(
            "Sign out",
            "End this app's session on the current deployment.",
            Action::Logout,
        );
    } else {
        if installed && model.is_some() {
            page.item(
                format!("Launch {}", tool.label()),
                "Launch the client with the current model. Exit the client to return here.",
                Action::Launch(tool),
            );
        }
        page.item(
            "Set connection and model",
            "View compatible connections. Sign in to NyxID to add a provider in your browser.",
            Action::Configure(tool),
        );
        page.item(
            "Configuration profiles",
            "Back up the global settings file, import another file, or use a saved profile.",
            Action::Profiles(tool),
        );
        page.item(
            "Device sign-in",
            "Approve access in your browser, then select a connection.",
            Action::Login(tool),
        );
        page.item(
            "Restore a previous model",
            "Choose a previously used connection and model.",
            Action::History(tool),
        );
    }
    if installations.can_update() {
        page.item(
            format!("Update {} for this user", tool.label()),
            "Update the shared executable that this app installed for your user account.",
            Action::Install(tool, true),
        );
        let state = if settings.auto_update { "on" } else { "off" };
        page.item(
            format!("Auto-update  ·  {state}"),
            "Check for updates to this user installation when the tool launches.",
            Action::Auto(tool, !settings.auto_update),
        );
    }
    Ok(page)
}

fn services_page(store: &Store, tool: Tool, all: bool) -> Result<Page> {
    let nyx = Nyx::new(store)?;
    if let Err(error) = nyx.token() {
        let mut page = Page::new(
            "Sign in to NyxID",
            format!("{}. Sign in to select a connection.", visible(error.to_string())),
        );
        page.item(
            "Device sign-in",
            "Enter the device code in your browser to authorize this app.",
            Action::Login(tool),
        );
        page.item(
            "Resume device sign-in",
            "Continue the pending request after approving it in your browser.",
            Action::Resume(tool),
        );
        return Ok(page);
    }
    let services = nyx.services(tool, all)?;
    let intro = if services.is_empty() {
        "No connections found. For a multi-protocol gateway, try other connections. To add a provider, create a connection and grant access during device sign-in."
    } else {
        "Select a connection by name and instance ID, then select or enter a model ID."
    };
    let mut page = Page::new(format!("{} · Select a connection", tool.label()), intro);
    for service in services {
        let title = format!("{}  ·  {}", visible(&service.name), visible(&service.id));
        page.item(
            title,
            format!("Endpoint: {}", visible(&service.endpoint)),
            Action::Models(tool, Rc::new(service)),
        );
    }
    if !all {
        page.item(
            "Use other connections with this protocol",
            "For multi-protocol gateways, check that the upstream supports this client's request format.",
            Action::OtherConnections(tool),
        );
    }
    page.item(
        "Add provider connection",
        "Authorize a provider on the NyxID connection page.",
        Action::Providers(tool),
    );
    Ok(page)
}

fn models_page(store: &Store, tool: Tool, service: Rc<Service>) -> Result<Page> {
    let nyx = Nyx::new(store)?;
    let (models, intro) = match nyx.models(&service) {
        Ok(models) if models.is_empty() => (
            models,
            "This connection has no model list. Enter the model ID from your provider.".into(),
        ),
        Ok(models) => (
            models,
            format!(
                "Connection: {}  ·  {}",
                visible(&service.name),
                visible(&service.id)
            ),
        ),
        Err(error) => (
            Vec::new(),
            format!(
                "Could not load models: {}. Go back to retry or enter a known model ID.",
                visible(format!("{error:#}"))
            ),
        ),
    };
    let mut page = Page::new("Select a model", intro);
    for model in models {
        page.item(
            visible(&model),
            "Use this model with the current client.",
            Action::Select(tool, service.clone(), model),
        );
    }
    page.item(
        "Enter model ID",
        "Enter the full model ID from your provider.",
        Action::Manual(tool, service),
    );
    Ok(page)
}

fn profiles_page(store: &Store, tool: Tool, focus: Option<&str>) -> Result<Page> {
    let names = store.profiles(tool)?;
    let intro = if names.is_empty() {
        "No saved profiles yet. Back up your current global configuration or import a settings file."
    } else {
        "Select a saved profile to use it for one launch or restore it as the global configuration."
    };
    let mut page = Page::new(format!("{} · Configuration profiles", tool.label()), intro);
    page.item(
        "Back up current configuration",
        "Save the current user's settings file, including whether it exists.",
        Action::Backup(tool),
    );
    page.item(
        "Import a configuration file",
        "Copy a settings file into a named profile.",
        Action::Import(tool),
    );
    for name in names {
        if focus == Some(name.as_str()) {
            page.selected = page.items.len();
        }
        page.item(
            visible(&name),
            "Use or restore this saved profile.",
            Action::Profile(tool, name),
        );
    }
    Ok(page)
}

fn profile_page(store: &Store, tool: Tool, name: String) -> Page {
    let mut page = Page::new(
        format!("{} · {}", tool.label(), visible(&name)),
        "Applying this profile changes the global settings file. The app first saves the current settings as a recovery profile.",
    );
    if store.installations(tool).available() {
        page.item("Launch once with this profile",
            "Start the client with these settings for this session. Your global configuration stays in place.",
            Action::LaunchProfile(tool, name.clone()));
    }
    page.item(
        "Apply to global configuration",
        "Back up the current settings, then switch the global settings file to this profile.",
        Action::ApplyProfile(tool, name),
    );
    page
}

struct App {
    pages: Vec<Page>,
    feedback: String,
    failed: bool,
    open_on_host: bool,
}

impl App {
    fn new(store: &Store) -> Self {
        Self {
            pages: vec![home(store)],
            feedback: String::new(),
            failed: false,
            open_on_host: false,
        }
    }
    fn current(&self) -> &Page {
        self.pages.last().expect("home page")
    }
    fn current_mut(&mut self) -> &mut Page {
        self.pages.last_mut().expect("home page")
    }
    fn reset_tool(&mut self, store: &Store, tool: Tool) -> Result<()> {
        let mut root = home(store);
        root.selected = Tool::ALL.iter().position(|t| *t == tool).unwrap_or(0);
        self.pages = vec![root, tool_page(store, tool)?];
        Ok(())
    }
    fn show_profiles(&mut self, store: &Store, tool: Tool, focus: Option<&str>) -> Result<()> {
        let page = profiles_page(store, tool, focus)?;
        self.reset_tool(store, tool)?;
        self.pages.push(page);
        Ok(())
    }
    fn message(&mut self, message: impl Into<String>, failed: bool) {
        self.feedback = message.into();
        self.failed = failed;
    }
}

fn box_block(title: &str) -> Block<'_> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(Line::styled(
            format!(" {title} "),
            Style::default().fg(ACCENT),
        ))
}

fn wrapped_height(text: &str, width: u16) -> u16 {
    let width = usize::from(width).max(1);
    text.lines()
        .map(|s| Line::raw(s).width().div_ceil(width).max(1))
        .sum::<usize>()
        .min(u16::MAX as usize) as u16
}

fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    if area.width < 20 || area.height < 6 {
        frame.render_widget(
            Paragraph::new("Enlarge the window. Esc: back. q: quit.").wrap(Wrap { trim: false }),
            area,
        );
        return;
    }
    let page = app.current();
    let wide = area.width >= 88 && page.input.is_none();
    let body = area.inner(Margin {
        horizontal: 1,
        vertical: 0,
    });
    let intro_lines =
        wrapped_height(&page.intro, body.width).min(body.height.saturating_sub(6).max(1));
    let feedback_lines = wrapped_height(&app.feedback, body.width)
        .min(4)
        .min(body.height.saturating_sub(8));
    let [header, intro, middle, feedback, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(intro_lines),
        Constraint::Min(2),
        Constraint::Length(feedback_lines),
        Constraint::Length(1),
    ])
    .areas(body);
    frame.render_widget(
        Paragraph::new(Line::styled(
            format!("Nyx LLM  /  {}", page.title),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        )),
        header,
    );
    frame.render_widget(
        Paragraph::new(page.intro.as_str()).wrap(Wrap { trim: false }),
        intro,
    );
    if let Some(image) = &page.qr {
        let width = image
            .lines()
            .next()
            .map(|line| line.chars().count())
            .unwrap_or(0) as u16;
        let height = image.lines().count() as u16;
        if width <= middle.width && height <= middle.height {
            let qr_area = Rect::new(
                middle.x + (middle.width - width) / 2,
                middle.y + (middle.height - height) / 2,
                width,
                height,
            );
            frame.render_widget(
                Paragraph::new(image.as_str()).style(
                    Style::default()
                        .fg(Color::Rgb(0, 0, 0))
                        .bg(Color::Rgb(255, 255, 255)),
                ),
                qr_area,
            );
        } else {
            frame.render_widget(
                Paragraph::new("Open the URL above or enlarge the window to scan the code.")
                    .wrap(Wrap { trim: false }),
                middle,
            );
        }
    } else if let Some((_, value)) = &page.input {
        let input = Paragraph::new(format!("{value}▏"))
            .wrap(Wrap { trim: false })
            .block(box_block("Input"));
        frame.render_widget(input, middle);
    } else {
        let (menu, detail) = if wide {
            let [menu, detail] = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
                .areas(middle);
            (menu, Some(detail))
        } else if middle.height >= 9 {
            let [menu, detail] =
                Layout::vertical([Constraint::Min(5), Constraint::Length(3)]).areas(middle);
            (menu, Some(detail))
        } else {
            (middle, None)
        };
        let items: Vec<_> = page
            .items
            .iter()
            .map(|i| ListItem::new(i.title.as_str()))
            .collect();
        let list = List::new(items)
            .block(box_block("Actions"))
            .highlight_symbol("› ")
            .highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            );
        let mut state = ListState::default().with_selected(Some(page.selected));
        frame.render_stateful_widget(list, menu, &mut state);
        if let Some(area) = detail
            && let Some(item) = page.items.get(page.selected)
        {
            frame.render_widget(
                Paragraph::new(item.help.as_str())
                    .block(box_block("Details"))
                    .wrap(Wrap { trim: false }),
                area,
            );
        }
    }
    let style = Style::default().fg(if app.failed {
        Color::LightRed
    } else {
        Color::Green
    });
    frame.render_widget(
        Paragraph::new(app.feedback.as_str())
            .style(style)
            .wrap(Wrap { trim: false }),
        feedback,
    );
    let keys = if page.qr.is_some() {
        "Enter / Esc back     q quit"
    } else if matches!(&page.input, Some((Field::ImportPath(_), _))) {
        "Enter next  Esc back  Ctrl-U clear"
    } else if page.input.is_some() {
        "Enter save  Esc back  Ctrl-U clear"
    } else if body.width < 45 {
        "↑↓ move  Enter select  Esc back"
    } else {
        "↑↓ move    Enter select    Esc back    q quit"
    };
    frame.render_widget(
        Paragraph::new(keys).style(Style::default().fg(ACCENT)),
        footer,
    );
}

#[derive(Clone, Copy, PartialEq)]
enum TerminalMode {
    Original,
    Transition,
    Fullscreen,
}

struct Screen {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    mode: TerminalMode,
}

impl Screen {
    fn new() -> Result<Self> {
        let mut screen = Self {
            terminal: Terminal::new(CrosstermBackend::new(io::stdout()))?,
            mode: TerminalMode::Original,
        };
        screen.enter()?;
        Ok(screen)
    }
    fn enter(&mut self) -> Result<()> {
        self.mode = TerminalMode::Transition;
        enable_raw_mode()?;
        execute!(
            self.terminal.backend_mut(),
            EnterAlternateScreen,
            EnableBracketedPaste
        )?;
        self.terminal.clear()?;
        self.mode = TerminalMode::Fullscreen;
        Ok(())
    }
    fn leave(&mut self) -> Result<()> {
        if self.mode != TerminalMode::Original {
            self.mode = TerminalMode::Transition;
            let raw = disable_raw_mode();
            let screen = execute!(
                self.terminal.backend_mut(),
                DisableBracketedPaste,
                Show,
                LeaveAlternateScreen
            );
            raw?;
            screen?;
            self.mode = TerminalMode::Original;
        }
        Ok(())
    }
    fn draw(&mut self, app: &App) -> Result<()> {
        self.terminal.draw(|frame| render(frame, app))?;
        Ok(())
    }
    fn handoff<T>(&mut self, run: impl FnOnce() -> Result<T>) -> Result<T> {
        self.leave()?;
        let outcome = run();
        self.enter()?;
        outcome
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.leave();
    }
}

fn authorization_page(tool: Tool, challenge: nyx::Challenge) -> Page {
    let mut page = Page::new(
        "NyxID device authorization",
        format!(
            "Sign-in URL: {}\nDevice code: {}\nEnter the code in your browser, select your connections, and approve access. Then choose Continue sign-in.",
            visible(&challenge.url),
            visible(&challenge.code)
        ),
    );
    page.item(
        "Open authorization page",
        "You can also open the URL above on another device.",
        Action::OpenAuthorization(tool, challenge.clone()),
    );
    page.item(
        "Continue sign-in",
        "Check whether this request was approved. You can also resume it from the NyxID menu.",
        Action::Resume(tool),
    );
    page.item(
        "Show QR code",
        "Scan the code with your phone, then enter the device code shown here.",
        Action::Qr(challenge.url, Some(challenge.code)),
    );
    page
}

fn handoff_to_browser(app: &mut App, tool: Tool, url: &str, request: Option<&str>) -> Result<bool> {
    let Some(dir) = std::env::var_os("NYX_LLM_BROWSER_DIR") else {
        return Ok(false);
    };
    let dir = PathBuf::from(dir);
    nyx::browser_url(url)?;
    std::fs::write(dir.join("tool"), tool.name())?;
    if let Some(id) = request {
        std::fs::write(dir.join("request"), id)?;
    }
    std::fs::write(dir.join("url"), url)?;
    app.open_on_host = true;
    Ok(true)
}

fn open_form(app: &mut App, tool: Tool, url: &str) -> Result<bool> {
    if handoff_to_browser(app, tool, url, None)? {
        return Ok(false);
    }
    form_feedback(app, open_browser(url).is_ok());
    Ok(true)
}

fn form_page(tool: Tool, url: &str) -> Page {
    let mut page = Page::new(
        "Enter provider credentials",
        format!(
            "Connection URL: {}\nSave your credentials in the browser, then return here to load connections.",
            visible(url)
        ),
    );
    page.item(
        "Load connections",
        "Load the connections available to your NyxID account.",
        Action::Configure(tool),
    );
    page.item(
        "Reopen in browser",
        "Open the same provider form again.",
        Action::OpenForm(tool, url.into()),
    );
    page.item(
        "Show QR code",
        "Scan the code with your phone to open the form.",
        Action::Qr(url.into(), None),
    );
    page
}

fn form_feedback(app: &mut App, opened: bool) {
    if opened {
        app.message("Requested the page in your browser.", false);
    } else {
        app.message("Could not open the browser. Copy the URL above or select Show QR code.", true);
    }
}

fn open_browser(address: &str) -> Result<()> {
    let url = nyx::browser_url(address)?;
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let result = Command::new(program)
        .arg(url.as_str())
        .env_remove("NYXID_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("Could not open the browser. Open the URL above manually")?;
    ensure!(result.success(), "The browser did not open. Open the URL above manually");
    Ok(())
}

fn busy(action: &Action) -> Option<&'static str> {
    match action {
        Action::Install(..) => Some("Installing the official tool. The installer will use this terminal…"),
        Action::Login(_) => Some("Requesting device authorization…"),
        Action::Resume(_) => Some("Resuming device sign-in. Approve the request in your browser…"),
        Action::Configure(_) => Some("Loading your account and compatible connections…"),
        Action::Connect(..) => Some("Preparing the provider connection page…"),
        Action::Models(..) => Some("Loading models for this connection…"),
        Action::Verify | Action::Logout => Some("Checking account status…"),
        Action::OpenAuthorization(..) => Some("Opening the browser…"),
        Action::Launch(_) | Action::LaunchProfile(..) => Some("Starting the client…"),
        _ => None,
    }
}

fn apply(app: &mut App, screen: &mut Screen, store: &Store, action: Action) -> Result<bool> {
    app.message("", false);
    if let Some(message) = busy(&action) {
        app.message(message, false);
        screen.draw(app)?;
        app.message("", false);
    }
    match action {
        Action::Quit => return Ok(false),
        Action::Back => {
            if app.pages.len() == 1 {
                return Ok(false);
            }
            app.pages.pop();
        }
        Action::Tool(tool) => app.pages.push(tool_page(store, tool)?),
        Action::Install(tool, update) => {
            screen.handoff(|| store.install(tool, update))?;
            app.reset_tool(store, tool)?;
            app.message(format!("{} is ready.", tool.label()), false);
        }
        Action::Login(tool) => {
            let challenge = screen.handoff(|| {
                println!("Preparing NyxID and requesting a device code…");
                Nyx::new(store)?.login()
            })?;
            app.pages.push(authorization_page(tool, challenge));
        }
        Action::OpenAuthorization(tool, challenge) => {
            if handoff_to_browser(app, tool, &challenge.url, Some(&challenge.request_id))? {
                return Ok(false);
            }
            if open_browser(&challenge.url).is_ok() {
                app.message("Approve access in your browser, then return here.", false);
            } else {
                app.pages.push(Page::qr(&challenge.url, Some(&challenge.code))?);
                app.message("Could not open a desktop browser. Scan the QR code or open the URL above.", false);
            }
        }
        Action::Qr(url, code) => app.pages.push(Page::qr(&url, code.as_deref())?),
        Action::Resume(tool) => {
            Nyx::new(store)?.resume_once()?;
            app.reset_tool(store, tool)?;
            if tool != Tool::Nyxid {
                app.pages.push(services_page(store, tool, false)?);
            }
            app.message("Device sign-in complete.", false);
        }
        Action::Verify => {
            Nyx::new(store)?.token()?;
            app.message("Found sign-in credentials for this deployment.", false);
        }
        Action::Logout => {
            let result = Nyx::new(store)?.logout()?;
            app.message(result, false);
        }
        Action::OtherConnections(tool) => app.pages.push(services_page(store, tool, true)?),
        Action::Configure(tool) => {
            let page = services_page(store, tool, false)?;
            app.reset_tool(store, tool)?;
            app.pages.push(page);
        }
        Action::Providers(tool) => {
            let mut page = Page::new(
                "Add provider connection",
                "Choose an upstream to open the provider form on NyxID.",
            );
            for upstream in [Upstream::Aelf, Upstream::Official] {
                page.item(
                    upstream.label(),
                    format!("Add a connection for {}.", tool.label()),
                    Action::Connect(tool, upstream),
                );
            }
            app.pages.push(page);
        }
        Action::Connect(tool, upstream) => {
            let url = Nyx::new(store)?.connect(tool, upstream)?;
            app.pages.push(form_page(tool, &url));
            return open_form(app, tool, &url);
        }
        Action::OpenForm(tool, url) => return open_form(app, tool, &url),
        Action::Models(tool, service) => app.pages.push(models_page(store, tool, service)?),
        Action::Manual(tool, service) => app.pages.push(Page::form(
            "Enter model ID",
            "Enter the full model ID from your provider and press Enter to apply it.",
            Field::Model(tool, service),
            String::new(),
        )),
        Action::Select(tool, service, model) => {
            ensure!(!model.is_empty(), "Enter a model ID");
            let value = Nyx::new(store)?.selection(&service, &model)?;
            store.select(tool, value)?;
            app.reset_tool(store, tool)?;
            app.message(format!("Applied model {}.", visible(model)), false);
        }
        Action::History(tool) => {
            let history = store.settings(tool)?.history;
            let mut page = Page::new("Restore a previous model", "Select a saved configuration to use it again.");
            for revision in history {
                let old = revision.selection;
                page.item(
                    format!("{}  ·  {}", visible(old.name), visible(old.model)),
                    format!(
                        "Connection instance: {}\nSnapshot: {}",
                        visible(old.id),
                        visible(&revision.snapshot_id)
                    ),
                    Action::Restore(tool, revision.snapshot_id),
                );
            }
            if page.items.is_empty() {
                page.intro = "No previous models yet. After switching models, you can restore a selection here.".into();
                page.item("Back to tool", "View settings for this tool.", Action::Back);
            }
            app.pages.push(page);
        }
        Action::Restore(tool, id) => {
            store.restore(tool, &id)?;
            app.reset_tool(store, tool)?;
            app.message("Restored the selected model.", false);
        }
        Action::Launch(tool) => {
            let status = screen.handoff(|| launch::run(store, tool, &[]))?;
            app.reset_tool(store, tool)?;
            app.message(
                format!("{} exited with status {status}.", tool.label()),
                status != 0,
            );
        }
        Action::Profiles(tool) => app.pages.push(profiles_page(store, tool, None)?),
        Action::Backup(tool) => app.pages.push(Page::form(
            "Back up current configuration",
            "Enter a new name for this backup.",
            Field::ProfileName(tool, None),
            String::new(),
        )),
        Action::Import(tool) => {
            let filename = if tool == Tool::Codex {
                "config.toml"
            } else {
                "settings.json"
            };
            app.pages.push(Page::form(
                "Import a configuration file",
                &format!("Enter the path to a {} file or a backup of it, then press Enter to name this profile.", filename),
                Field::ImportPath(tool), String::new()));
        }
        Action::NameImport(tool, value) => {
            ensure!(!value.is_empty(), "Enter the path to the settings file.");
            let path = match value.strip_prefix("~/") {
                Some(rest) => {
                    PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(rest)
                }
                None => PathBuf::from(value),
            };
            let intro = format!(
                "Importing {}. Enter a new profile name.",
                path.to_string_lossy().escape_debug()
            );
            app.pages.push(Page::form(
                "Name imported profile",
                &intro,
                Field::ProfileName(tool, Some(path)),
                String::new(),
            ));
        }
        Action::SaveProfile(tool, path, name) => {
            ensure!(!name.is_empty(), "Enter a profile name.");
            if let Some(path) = path {
                store.import_profile(tool, &name, &path)?;
            } else {
                store.backup_profile(tool, &name)?;
            }
            app.show_profiles(store, tool, Some(&name))?;
            app.message(format!("Saved profile {}.", visible(name)), false);
        }
        Action::Profile(tool, name) => app.pages.push(profile_page(store, tool, name)),
        Action::ApplyProfile(tool, name) => {
            let backup = store.apply_profile(tool, &name)?;
            app.show_profiles(store, tool, Some(&backup))?;
            app.message(
                format!(
                    "Applied {} globally. To undo, apply {}.",
                    visible(name),
                    visible(backup)
                ),
                false,
            );
        }
        Action::LaunchProfile(tool, name) => {
            let status = screen.handoff(|| launch::run_profile(store, tool, &name, &[]))?;
            app.message(
                format!("{} exited with status {status}.", tool.label()),
                status != 0,
            );
        }
        Action::Auto(tool, on) => {
            store.auto(tool, on)?;
            app.reset_tool(store, tool)?;
            app.message(
                if on {
                    "Auto-update enabled."
                } else {
                    "Auto-update disabled."
                },
                false,
            );
        }
        Action::Deployment => {
            let base = Nyx::new(store)?.base;
            app.pages.push(Page::form(
                "Change deployment URL",
                "Enter the full NyxID deployment URL. Press Ctrl-U to clear the field.",
                Field::Base,
                base.to_string(),
            ));
        }
        Action::SetBase(value) => {
            nyx::set_base(store, &value)?;
            app.reset_tool(store, Tool::Nyxid)?;
            app.message("Deployment URL saved.", false);
        }
    }
    Ok(true)
}

pub fn run(store: &Store) -> Result<i32> {
    let mut app = App::new(store);
    if let (Some(dir), Some(result)) = (
        std::env::var_os("NYX_LLM_BROWSER_DIR"),
        std::env::var("NYX_LLM_BROWSER_RESULT")
            .ok()
            .filter(|s| !s.is_empty()),
    ) {
        use clap::ValueEnum;
        let dir = std::path::PathBuf::from(dir);
        let tool = Tool::from_str(&std::fs::read_to_string(dir.join("tool"))?, false)
            .map_err(anyhow::Error::msg)?;
        let url = std::fs::read_to_string(dir.join("url"))?;
        nyx::browser_url(&url)?;
        std::fs::remove_file(dir.join("url"))?;
        std::fs::remove_file(dir.join("tool"))?;
        app.reset_tool(store, tool)?;
        let request = dir.join("request");
        if request.try_exists()? {
            let id = std::fs::read_to_string(&request)?;
            std::fs::remove_file(request)?;
            let pending = Nyx::new(store)?.pending_challenge()?;
            if let Some(challenge) = pending.filter(|c| c.request_id == id && c.url == url) {
                app.pages.push(authorization_page(tool, challenge));
                if result == "opened" {
                    app.current_mut().selected = 1; // Continue sign-in after browser approval.
                    app.message("Approve access in your browser, then continue sign-in.", false);
                } else {
                    app.message("Could not open the browser. Use the URL above or select Show QR code.", true);
                }
            } else {
                app.message("This device request is no longer pending. Check your sign-in status.", false);
            }
        } else {
            app.pages.push(form_page(tool, &url));
            form_feedback(&mut app, result == "opened");
        }
    }
    let mut screen = Screen::new()?;
    loop {
        screen.draw(&app)?;
        let action = match event::read()? {
            Event::Key(key) => app.current_mut().key(key),
            Event::Paste(text) => {
                if let Some((_, value)) = &mut app.current_mut().input {
                    value.push_str(&visible(text));
                }
                None
            }
            _ => None,
        };
        if let Some(action) = action {
            match apply(&mut app, &mut screen, store, action) {
                Ok(false) => break,
                Ok(true) => {}
                Err(error) if screen.mode != TerminalMode::Fullscreen => return Err(error),
                Err(error) => app.message(visible(format!("{error:#}")), true),
            }
        }
    }
    screen.leave()?;
    Ok(if app.open_on_host { 79 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn arrows_change_tool_and_escape_goes_back() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = Store(temp.path().to_owned());
        let mut page = home(&store);
        page.key(press(KeyCode::Down));
        assert!(matches!(
            page.key(press(KeyCode::Enter)),
            Some(Action::Tool(Tool::Codex))
        ));
        page.key(press(KeyCode::End));
        page.key(press(KeyCode::Down));
        assert!(matches!(
            page.key(press(KeyCode::Enter)),
            Some(Action::Tool(Tool::Agy))
        ));
        assert!(matches!(page.key(press(KeyCode::Esc)), Some(Action::Back)));
        Ok(())
    }

    #[test]
    fn edit_field_accepts_unicode_and_q_as_text() {
        let mut page = Page::form("Deployment", "", Field::Base, "旧".into());
        page.key(press(KeyCode::Backspace));
        for c in "新q".chars() {
            page.key(press(KeyCode::Char(c)));
        }
        assert!(matches!(page.key(press(KeyCode::Enter)),Some(Action::SetBase(s)) if s=="新q"));
        page.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(matches!(page.key(press(KeyCode::Enter)),Some(Action::SetBase(s)) if s.is_empty()));
        assert_eq!(visible("ID\u{1b}\n"), "ID");
    }

    #[test]
    fn imported_profile_keeps_its_source_and_name_through_both_fields() {
        let path = "files/my settings.json";
        let mut path_page = Page::form("Import", "", Field::ImportPath(Tool::Claude), path.into());
        assert!(matches!(path_page.key(press(KeyCode::Enter)),
            Some(Action::NameImport(Tool::Claude, value)) if value == path));
        let mut name_page = Page::form(
            "Name",
            "",
            Field::ProfileName(Tool::Claude, Some(path.into())),
            "Home office".into(),
        );
        assert!(matches!(name_page.key(press(KeyCode::Enter)),
            Some(Action::SaveProfile(Tool::Claude, Some(source), name)) if source == PathBuf::from(path) && name == "Home office"));
        let mut backup = Page::form(
            "Backup",
            "",
            Field::ProfileName(Tool::Codex, None),
            "Original".into(),
        );
        assert!(
            matches!(backup.key(press(KeyCode::Enter)), Some(Action::SaveProfile(Tool::Codex, None, name)) if name == "Original")
        );
    }

    #[test]
    fn newly_saved_profile_is_selected_and_can_be_applied() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store(dir.path().join("state"));
        let source = dir.path().join("example.toml");
        std::fs::write(&source, "model = 'sample'\n")?;
        store.import_profile(Tool::Codex, "Work", &source)?;
        let mut page = profiles_page(&store, Tool::Codex, Some("Work"))?;
        assert!(matches!(page.key(press(KeyCode::Enter)),
            Some(Action::Profile(Tool::Codex, name)) if name == "Work"));
        let mut details = profile_page(&store, Tool::Codex, "Work".into());
        details.key(press(KeyCode::End));
        assert!(matches!(details.key(press(KeyCode::Enter)),
            Some(Action::ApplyProfile(Tool::Codex, name)) if name == "Work"));
        assert!(details.intro.contains("recovery profile"));
        Ok(())
    }

    #[test]
    fn qr_encodes_the_url_alone_and_falls_back_to_text() -> Result<()> {
        let url = "https://id.example/device";
        let page = Page::qr(url, Some("NX-1234"))?;
        assert_eq!(page.qr, Page::qr(url, None)?.qr);
        let image = page.qr.as_deref().unwrap();
        assert!(image.lines().next().unwrap().chars().all(|c| c == ' '));
        let app = App {
            pages: vec![page],
            feedback: String::new(),
            failed: false,
            open_on_host: false,
        };
        for (w, h, enough_room) in [(80, 32, true), (44, 12, false)] {
            let mut term = Terminal::new(TestBackend::new(w, h))?;
            term.draw(|frame| render(frame, &app))?;
            let cells = &term.backend().buffer().content;
            let has_code = cells.iter().any(|cell| {
                matches!(cell.symbol(), "▄" | "▀" | "█") && cell.bg == Color::Rgb(255, 255, 255)
            });
            assert_eq!(has_code, enough_room);
            let contents: String = cells.iter().map(|cell| cell.symbol()).collect();
            assert!(contents.contains(url) && contents.contains("NX-1234"));
        }
        Ok(())
    }

    #[test]
    fn device_page_keeps_the_address_and_code_visible_on_a_small_terminal() -> Result<()> {
        let page = authorization_page(Tool::Nyxid, nyx::Challenge {
            url: "https://id.example/device".into(),
            code: "NX-1234".into(),
            request_id: "abcd".into(),
        });
        let app = App {
            pages: vec![page],
            feedback: String::new(),
            failed: false,
            open_on_host: false,
        };
        let mut term = Terminal::new(TestBackend::new(44, 12))?;
        term.draw(|frame| render(frame, &app))?;
        let contents: String = term
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(contents.contains("https://id.example/device"));
        assert!(contents.contains("NX-1234"));
        Ok(())
    }

    #[test]
    fn narrow_and_wide_layouts_show_selected_tool_and_keys() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = Store(temp.path().to_owned());
        let mut app = App::new(&store);
        app.current_mut().key(press(KeyCode::Down));
        for (w, h) in [(44, 14), (100, 24)] {
            let mut term = Terminal::new(TestBackend::new(w, h))?;
            term.draw(|frame| render(frame, &app))?;
            let buffer = term.backend().buffer();
            let contents: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
            assert!(contents.contains("Codex") && contents.contains("Enter"));
            assert!(buffer.content.iter().any(|cell| cell.symbol() == "›"));
        }
        Ok(())
    }
}
