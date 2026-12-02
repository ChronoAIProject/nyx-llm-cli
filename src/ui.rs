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
    Browse(String, Option<String>),
    Qr(String, Option<String>),
    Models(Tool, Rc<Service>),
    Manual(Tool, Rc<Service>),
    Select(Tool, Rc<Service>, String),
    History(Tool),
    Restore(Tool, String),
    Launch(Tool),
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
            .context("Could not create a QR code. Open the URL in a browser.")?
            .render::<Dense1x2>()
            .build();
        let mut intro = format!("URL  {}", visible(address));
        if let Some(code) = device_code {
            intro.push_str(&format!("\nDevice code  {}", visible(code)));
        }
        let mut page = Self::new("Scan with your phone", intro);
        page.qr = Some(image);
        page.item("Back", "Return to the authorization page.", Action::Back);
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
        "Choose a tool and press Enter to install or configure it.",
    );
    for tool in Tool::ALL {
        let installations = store.installations(tool);
        let help = match tool {
            Tool::Nyxid => "Manage device sign-in, your NyxID account and the server URL.",
            Tool::Codex => {
                "Install OpenAI Codex, choose a model through NyxID and start the client."
            }
            Tool::Claude => {
                "Install Claude Code and choose a model that supports the Anthropic API."
            }
            Tool::Agy => {
                "Install Google Antigravity and choose a model that supports the Google API."
            }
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
    let installed = installations.managed.is_some();
    let model = settings.current.as_ref().map(|r| &r.selection);
    let mut intro = if tool == Tool::Nyxid {
        format!("NyxID server  {}", visible(Nyx::new(store)?.base.as_str()))
    } else if let Some(selection) = model {
        format!(
            "Current model  {}  ·  {}",
            visible(&selection.name),
            visible(&selection.model)
        )
    } else {
        "Sign in to NyxID, then choose a connection and model.".into()
    };
    for location in installations.locations() {
        intro.push('\n');
        intro.push_str(&location);
    }
    let mut page = Page::new(tool.label(), intro);
    if !installed {
        page.item(
            format!("Install {} for this app", tool.label()),
            format!(
                "Install the official release in {} for use by this app.",
                store
                    .dir(tool)
                    .join("versions")
                    .to_string_lossy()
                    .escape_debug()
            ),
            Action::Install(tool, false),
        );
    }
    if tool == Tool::Nyxid {
        page.item(
            "Sign in with a device code",
            "Get a URL and device code. You can approve the request on another device.",
            Action::Login(tool),
        );
        page.item(
            "Resume device sign-in",
            "Check the pending request after you approve it in your browser.",
            Action::Resume(tool),
        );
        page.item(
            "Check sign-in status",
            "Check whether credentials are available for this NyxID server.",
            Action::Verify,
        );
        page.item(
            "Change NyxID server",
            "Enter your self-hosted NyxID server URL. Each server has its own sign-in.",
            Action::Deployment,
        );
        page.item(
            "Sign out",
            "Sign out of this app on the current NyxID server.",
            Action::Logout,
        );
    } else {
        if installed && model.is_some() {
            page.item(
                format!("Launch {}", tool.label()),
                "Start the client with the current model. Exit the client to return here.",
                Action::Launch(tool),
            );
        }
        page.item(
            "Choose a connection and model",
            "View compatible connections. You can sign in to NyxID and add a provider in your browser.",
            Action::Configure(tool),
        );
        page.item(
            "Sign in with a device code",
            "Approve sign-in in your browser, then choose a connection.",
            Action::Login(tool),
        );
        page.item(
            "Restore a previous model",
            "Choose a connection and model you used earlier.",
            Action::History(tool),
        );
    }
    if installed {
        page.item(
            format!("Update {}", tool.label()),
            "Download and verify the official release, then switch to it.",
            Action::Install(tool, true),
        );
    }
    let state = if settings.auto_update { "On" } else { "Off" };
    page.item(
        format!("Auto-update this copy  ·  {state}"),
        "Check for updates when you use this app’s copy of the tool.",
        Action::Auto(tool, !settings.auto_update),
    );
    Ok(page)
}

fn services_page(store: &Store, tool: Tool, all: bool) -> Result<Page> {
    let nyx = Nyx::new(store)?;
    if let Err(error) = nyx.token() {
        let mut page = Page::new(
            "Sign in to NyxID",
            format!(
                "{}\nSign in to choose a connection.",
                visible(error.to_string())
            ),
        );
        page.item(
            "Sign in with a device code",
            "Enter the device code in your browser to authorize this app.",
            Action::Login(tool),
        );
        page.item(
            "Resume device sign-in",
            "If you already approved the request, check its status here.",
            Action::Resume(tool),
        );
        return Ok(page);
    }
    let services = nyx.services(tool, all)?;
    let intro = if services.is_empty() {
        "No connections found. Choose Show other connections to use a multi-protocol gateway, or add a provider and authorize its connection during device sign-in."
    } else {
        "Choose a connection by name and instance ID, then pick a model or enter its ID."
    };
    let mut page = Page::new(format!("{} · Choose a connection", tool.label()), intro);
    for service in services {
        let title = format!("{}  ·  {}", visible(&service.name), visible(&service.id));
        page.item(
            title,
            format!("Endpoint  {}", visible(&service.endpoint)),
            Action::Models(tool, Rc::new(service)),
        );
    }
    if !all {
        page.item(
            "Show other connections",
            "For multi-protocol gateways. Check that the provider supports this client's request format.",
            Action::OtherConnections(tool),
        );
    }
    page.item(
        "Add a provider connection",
        "Authorize the provider on the NyxID connection page.",
        Action::Providers(tool),
    );
    Ok(page)
}

fn models_page(store: &Store, tool: Tool, service: Rc<Service>) -> Result<Page> {
    let nyx = Nyx::new(store)?;
    let (models, intro) = match nyx.models(&service) {
        Ok(models) if models.is_empty() => (
            models,
            "This connection does not list its models. Enter the model ID supplied by your provider.".into(),
        ),
        Ok(models) => (
            models,
            format!(
                "Connection  {}  ·  {}",
                visible(&service.name),
                visible(&service.id)
            ),
        ),
        Err(error) => (
            Vec::new(),
            format!(
                "Could not load models. {}\nGo back to retry, or enter a model ID you know.",
                visible(format!("{error:#}"))
            ),
        ),
    };
    let mut page = Page::new("Choose a model", intro);
    for model in models {
        page.item(
            visible(&model),
            "Use this model with the current client.",
            Action::Select(tool, service.clone(), model),
        );
    }
    page.item(
        "Enter a model ID",
        "Enter the full model ID supplied by your provider.",
        Action::Manual(tool, service),
    );
    Ok(page)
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
    // English labels wrap at word boundaries. Count complete words so the last
    // line of an instruction or an error still fits on smaller terminals.
    let mut rows = 0_usize;
    for line in text.lines() {
        let mut used = 0;
        rows += 1;
        for word in line.split_whitespace() {
            let length = Line::raw(word).width();
            if used > 0 && used + 1 + length > width {
                rows += 1;
                used = 0;
            }
            let end = used + usize::from(used > 0) + length;
            rows += end.saturating_sub(1) / width;
            used = end.saturating_sub(1) % width + 1;
        }
    }
    rows.min(u16::MAX as usize) as u16
}

fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    if area.width < 20 || area.height < 6 {
        frame.render_widget(
            Paragraph::new("Enlarge the window. Esc to go back, q to quit.")
                .wrap(Wrap { trim: false }),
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
                Paragraph::new("Open the URL above or enlarge the window to see the QR code.")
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
            let lines = page.items.get(page.selected).map_or(1, |item| {
                wrapped_height(&item.help, middle.width.saturating_sub(2))
            });
            let height = lines.saturating_add(2).min(middle.height - 5);
            let [menu, detail] =
                Layout::vertical([Constraint::Min(5), Constraint::Length(height)]).areas(middle);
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
        "Enter/Esc Back   q Quit"
    } else if page.input.is_some() {
        "Enter Save  Esc Back  Ctrl-U Clear"
    } else if body.width < 45 {
        "↑↓ Move  Enter Select  Esc Back"
    } else {
        "↑ ↓ Move     Enter Select     Esc Back     q Quit"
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

fn open_form(app: &mut App, tool: Tool, url: &str) -> Result<bool> {
    if let Some(dir) = std::env::var_os("NYX_LLM_BROWSER_DIR") {
        let dir = std::path::PathBuf::from(dir);
        // The Docker launcher reads the validated URL after the TUI has
        // restored the terminal. This directory belongs to one container.
        nyx::browser_url(url)?;
        std::fs::write(dir.join("tool"), tool.name())?;
        std::fs::write(dir.join("url"), url)?;
        app.open_on_host = true;
        return Ok(false);
    }
    form_feedback(app, open_browser(url).is_ok());
    Ok(true)
}

fn form_page(tool: Tool, url: &str) -> Page {
    let mut page = Page::new(
        "Enter provider credentials",
        format!(
            "Connection URL  {}\nSave the form in your browser, then return here to refresh the list.",
            visible(url)
        ),
    );
    page.item(
        "Refresh connections",
        "Load the connections available to your NyxID account.",
        Action::Configure(tool),
    );
    page.item(
        "Reopen form",
        "Open the same form in your browser.",
        Action::OpenForm(tool, url.into()),
    );
    page.item(
        "Show QR code",
        "Scan the code to fill out the form on your phone.",
        Action::Qr(url.into(), None),
    );
    page
}

fn form_feedback(app: &mut App, opened: bool) {
    if opened {
        app.message(
            "Finish the connection form in your browser, then return here.",
            false,
        );
    } else {
        app.message(
            "Could not open the browser. Copy the URL above or select Show QR code.",
            true,
        );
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
        .context("Could not open the browser. Open the URL above manually.")?;
    ensure!(
        result.success(),
        "The browser did not open. Open the URL above manually."
    );
    Ok(())
}

fn busy(action: &Action) -> Option<&'static str> {
    match action {
        Action::Install(..) => Some("Starting the official installer in this terminal…"),
        Action::Login(_) => Some("Requesting a device code…"),
        Action::Resume(_) => Some("Checking device approval…"),
        Action::Configure(_) => Some("Loading your account and compatible connections…"),
        Action::Connect(..) => Some("Preparing the provider connection page…"),
        Action::Models(..) => Some("Loading models for this connection…"),
        Action::Verify | Action::Logout => Some("Checking account status…"),
        Action::Browse(..) => Some("Opening the browser…"),
        Action::Launch(_) => Some("Opening the client in this terminal…"),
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
            let mut page = Page::new(
                "NyxID device sign-in",
                format!(
                    "Sign-in URL  {}\nDevice code  {}\nEnter the code in your browser, select your connections and approve. Then choose Continue sign-in.",
                    visible(&challenge.url),
                    visible(&challenge.code)
                ),
            );
            page.item(
                "Open sign-in page",
                "You can also open the URL above on another device.",
                Action::Browse(challenge.url.clone(), Some(challenge.code.clone())),
            );
            page.item(
                "Continue sign-in",
                "Check this request now. You can also resume it later from the NyxID menu.",
                Action::Resume(tool),
            );
            page.item(
                "Show QR code",
                "Scan the QR code with your phone, then enter the device code shown here.",
                Action::Qr(challenge.url, Some(challenge.code)),
            );
            app.pages.push(page);
        }
        Action::Browse(url, code) => match open_browser(&url) {
            Ok(()) => app.message(
                "Complete authorization in your browser, then return here.",
                false,
            ),
            Err(_) => {
                app.pages.push(Page::qr(&url, code.as_deref())?);
                app.message(
                    "Could not open the browser. Scan the QR code with your phone or open the URL above.",
                    false,
                );
            }
        },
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
            app.message(
                "Sign-in credentials are available for this NyxID server.",
                false,
            );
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
                "Add a provider connection",
                "Choose a provider to open its secure connection form in NyxID.",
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
            "Enter a model ID",
            "Enter the full model ID supplied by your provider, then press Enter.",
            Field::Model(tool, service),
            String::new(),
        )),
        Action::Select(tool, service, model) => {
            ensure!(!model.is_empty(), "Enter a model ID.");
            let value = Nyx::new(store)?.selection(&service, &model)?;
            store.select(tool, value)?;
            app.reset_tool(store, tool)?;
            app.message(format!("Applied model {}.", visible(model)), false);
        }
        Action::History(tool) => {
            let history = store.settings(tool)?.history;
            let mut page = Page::new(
                "Restore a previous model",
                "Select a previous connection and model to use them again.",
            );
            for revision in history {
                let old = revision.selection;
                page.item(
                    format!("{}  ·  {}", visible(old.name), visible(old.model)),
                    format!(
                        "Connection ID  {}\nSnapshot  {}",
                        visible(old.id),
                        visible(&revision.snapshot_id)
                    ),
                    Action::Restore(tool, revision.snapshot_id),
                );
            }
            if page.items.is_empty() {
                page.intro = "No previous selections yet. After you switch models, you can restore an earlier selection here.".into();
                page.item(
                    "Back to tool",
                    "Return to this tool's settings.",
                    Action::Back,
                );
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
                format!("{} exited with code {status}.", tool.label()),
                status != 0,
            );
        }
        Action::Auto(tool, on) => {
            store.auto(tool, on)?;
            app.reset_tool(store, tool)?;
            app.message(
                if on {
                    "Automatic updates are on."
                } else {
                    "Automatic updates are off."
                },
                false,
            );
        }
        Action::Deployment => {
            let base = Nyx::new(store)?.base;
            app.pages.push(Page::form(
                "Change NyxID server",
                "Enter the full NyxID server URL. Press Ctrl-U to clear the current URL.",
                Field::Base,
                base.to_string(),
            ));
        }
        Action::SetBase(value) => {
            nyx::set_base(store, &value)?;
            app.reset_tool(store, Tool::Nyxid)?;
            app.message("NyxID server URL saved.", false);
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
        app.pages.push(form_page(tool, &url));
        form_feedback(&mut app, result == "opened");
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
        let mut page = Page::form("Server", "", Field::Base, "旧".into());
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
        let mut page = Page::new(
            "NyxID device sign-in",
            "Sign-in URL  https://id.example/device\nDevice code  NX-1234\nApprove in your browser, then return here.",
        );
        page.item(
            "Open sign-in page",
            "Open the URL above in your browser.",
            Action::Browse("https://id.example/device".into(), None),
        );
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
        assert!(contents.contains("Sign-in URL"));
        assert!(contents.contains("Device code"));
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
            assert!(contents.contains("configure it.") && contents.contains("Actions"));
            assert!(buffer.content.iter().any(|cell| cell.symbol() == "›"));
        }
        Ok(())
    }
}
