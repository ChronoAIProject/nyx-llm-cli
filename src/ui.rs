use crate::{
    launch,
    nyx::{self, Nyx, Service, Upstream},
    state::{Store, Tool},
};
use anyhow::{Context, Result, ensure};
use crossterm::{
    cursor::Show,
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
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
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    time::{Duration, Instant},
};

const ACCENT: Color = Color::Cyan;

#[derive(Clone)]
enum Action {
    Automatic,
    Guided,
    Refresh,
    Client(Tool),
    Saved(Tool, String),
    Tool(Tool),
    Install(Tool, bool),
    Login(Tool),
    Resume(Tool, String),
    Verify,
    Logout,
    Configure(Tool),
    OtherConnections(Tool),
    Providers(Tool),
    Connect(Tool, Upstream),
    OpenForm(String),
    OpenAuthorization(String, String),
    Qr(String, Option<Rc<nyx::Challenge>>),
    Models(Tool, Rc<Service>),
    Manual(Tool, Rc<Service>),
    Select(Tool, Rc<Service>, String),
    History(Tool),
    Restore(Tool, String),
    Launch(Tool, String),
    Folder(Tool, String, PathBuf),
    CloneHere(Tool, String, PathBuf),
    CloneName(Tool, String, PathBuf, String),
    OpenProject(Tool, String, crate::project::Project),
    Profiles(Tool),
    Browse(Tool, PathBuf, bool),
    ImportFile(Tool, PathBuf),
    Confirmed(Box<Action>),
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

impl Item {
    fn filterable(&self) -> bool {
        matches!(self.action, Action::Models(..) | Action::Select(..))
    }
}

enum Field {
    Repository(Tool, String, PathBuf),
    Destination(Tool, String, PathBuf, String),
    Model(Tool, Rc<Service>),
    Base,
}

struct Page {
    title: String,
    intro: String,
    items: Vec<Item>,
    selected: usize,
    input: Option<(Field, String)>,
    filter: Option<String>,
    qr: Option<QrView>,
    sign_in: Option<nyx::Challenge>,
    // Keep the interrupted action only while its own sign-in page is open.
    after_login: Option<(String, Action)>,
    refresh: Option<Refresh>,
}

struct Refresh {
    base: String,
    next: Instant,
    renewals: u8,
    failures: u8,
    kind: Waiting,
}

#[derive(Clone)]
enum Waiting {
    Approval(Tool, String),
    Provider(Tool, Upstream, Option<String>, Vec<String>),
}

impl Waiting {
    fn interval(&self) -> Duration {
        Duration::from_secs(match self {
            Self::Approval(..) => 5,
            Self::Provider(..) => 3,
        })
    }
}

fn visible(text: impl AsRef<str>) -> String {
    text.as_ref()
        .chars()
        .filter(|ch| !ch.is_control())
        .collect()
}

fn edit(value: &mut String, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Backspace => {
            value.pop();
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => value.clear(),
        KeyCode::Char(ch)
            if !ch.is_control()
                && !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            value.push(ch)
        }
        _ => return false,
    }
    true
}

impl Page {
    fn new(title: impl Into<String>, intro: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            intro: intro.into(),
            items: vec![],
            selected: 0,
            input: None,
            filter: None,
            qr: None,
            sign_in: None,
            after_login: None,
            refresh: None,
        }
    }
    fn watch(&mut self, base: &str, kind: Waiting) {
        self.refresh = Some(Refresh {
            base: base.into(),
            next: Instant::now() + kind.interval(),
            renewals: 0,
            failures: 0,
            kind,
        });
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
    fn qr_image(address: &str) -> Result<String> {
        Ok(
            QrCode::with_error_correction_level(address.as_bytes(), EcLevel::L)
                .context("Could not generate a QR code. Open the URL directly")?
                .render::<Dense1x2>()
                .build(),
        )
    }
    fn qr(address: &str, challenge: Option<&nyx::Challenge>) -> Result<Self> {
        let mut page = Self::new("Scan QR code", "");
        page.qr = Some(QrView::new(address, challenge)?);
        page.item("Back", "Return to the authorization options.", Action::Back);
        Ok(page)
    }
    fn capture_sign_in_mouse(&self, area: Rect) -> bool {
        // Leave native selection to the terminal on the full URL page.
        self.sign_in.is_some()
            && area.width >= 20
            && area.height >= 6
            && self.qr.as_ref().is_some_and(|view| view.url_slice(area).is_none())
    }
    fn can_filter(&self) -> bool {
        self.items.first().is_some_and(Item::filterable)
    }
    fn visible_items(&self) -> impl Iterator<Item = &Item> {
        let query = self.filter.as_deref().unwrap_or_default().to_lowercase();
        self.items.iter().filter(move |item| {
            query.is_empty()
                || !item.filterable()
                || item.title.to_lowercase().contains(&query)
                || matches!(&item.action, Action::Models(_, service) if service.endpoint.to_lowercase().contains(&query))
        })
    }
    fn paste(&mut self, text: &str) {
        if let Some((_, value)) = &mut self.input {
            value.push_str(&visible(text));
        } else if let Some(query) = &mut self.filter {
            query.push_str(&visible(text));
            self.selected = 0;
        }
    }
    fn key(&mut self, key: KeyEvent) -> Option<Action> {
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return None;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Some(Action::Quit);
        }
        if key.code == KeyCode::Esc {
            if self.filter.take().is_some() {
                self.selected = 0;
                return None;
            }
            return Some(Action::Back);
        }
        if let Some(qr) = &mut self.qr {
            if matches!(self.refresh.as_ref().map(|r| &r.kind), Some(Waiting::Provider(..))) {
                match key.code {
                    KeyCode::Char('o') => return Some(Action::OpenForm(qr.url.clone())),
                    KeyCode::Char('q') => return Some(Action::Quit),
                    KeyCode::Enter => return Some(Action::Refresh),
                    _ => {}
                }
            }
            if key.code == KeyCode::Char('u') {
                qr.url_page = qr.url_page.wrapping_add(1);
                return None;
            }
            qr.url_page = 0;
        }
        if let Some(challenge) = &self.sign_in {
            return match key.code {
                KeyCode::Char('q') => Some(Action::Quit),
                KeyCode::Enter => Some(Action::Resume(Tool::Nyxid, challenge.request_id.clone())),
                KeyCode::Char('o') => Some(open_link(challenge, &challenge.url)),
                KeyCode::Char('m') => challenge
                    .manual_url
                    .as_deref()
                    .map(|url| open_link(challenge, url)),
                _ => None,
            };
        }
        if let Some((field, value)) = &mut self.input {
            if key.code == KeyCode::Enter {
                let value = value.trim().to_owned();
                return Some(match field {
                    Field::Base => Action::SetBase(value),
                    Field::Repository(tool, id, dir) => {
                        Action::CloneName(*tool, id.clone(), dir.clone(), value)
                    }
                    Field::Destination(tool, id, dir, address) => {
                        let mut directory = dir.clone();
                        if !value.is_empty() && value != "." && value != ".." && !value.contains('/') {
                            directory.push(value);
                        } else {
                            directory.clear();
                        }
                        Action::OpenProject(*tool, id.clone(), crate::project::Project {
                            directory,
                            repository: Some(address.clone()),
                        })
                    }
                    Field::Model(tool, service) => Action::Select(*tool, service.clone(), value),
                });
            }
            edit(value, key);
            return None;
        }
        if let Some(query) = &mut self.filter {
            if edit(query, key) {
                self.selected = 0;
                return None;
            }
        } else if key.code == KeyCode::Char('/') && self.can_filter() {
            self.filter = Some(String::new());
            return None;
        }
        let last = self.visible_items().count().saturating_sub(1);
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
                    .visible_items()
                    .nth(self.selected)
                    .map(|item| item.action.clone());
            }
            _ => {}
        }
        None
    }
}

fn open_link(challenge: &nyx::Challenge, url: &str) -> Action {
    Action::OpenAuthorization(url.into(), challenge.request_id.clone())
}

fn sign_in_page(mut challenge: nyx::Challenge) -> Result<Page> {
    challenge.url = nyx::browser_url(&challenge.url)?.into();
    let mut page = Page::new("Sign in to NyxID", "");
    page.qr = Some(QrView::new(&challenge.url, Some(&challenge))?);
    page.sign_in = Some(challenge);
    Ok(page)
}

fn retry_sign_in() -> Page {
    let mut page = Page::new("Sign in to NyxID", "Press Enter to request a sign-in link.");
    page.item(
        "Sign in again",
        "Resume a pending request or start a new one.",
        Action::Login(Tool::Nyxid),
    );
    page
}

fn clients_page(store: &Store) -> Page {
    let mut page = Page::new("Select a client", "Choose a client to use with NyxID.");
    for tool in Tool::ALL.into_iter().filter(|t| *t != Tool::Nyxid) {
        page.item(
            format!(
                "{}  ·  {}",
                tool.label(),
                store.installations(tool).status()
            ),
            "Choose a model and open a project.",
            Action::Client(tool),
        );
    }
    page
}

fn client_page(store: &Store, tool: Tool, installed: bool) -> Result<Page> {
    if !installed {
        let mut page = Page::new(tool.label(), "This client is not installed.");
        page.item(
            format!("Install {} for this user", tool.label()),
            "Install the official client and continue to model selection.",
            Action::Install(tool, false),
        );
        return Ok(page);
    }
    let Some(saved) = Nyx::new(store)?.settings(tool)?.current else {
        return services_page(store, tool, false);
    };
    let mut page = Page::new(
        tool.label(),
        format!(
            "Current model: {}\nConnection: {}  ·  {}",
            visible(saved.selection.model),
            visible(saved.selection.name),
            visible(saved.selection.id)
        ),
    );
    page.item(
        "Use saved model",
        "Continue to project selection.",
        Action::Saved(tool, saved.snapshot_id),
    );
    page.item(
        "Set connection and model",
        "Choose another connection or model.",
        Action::Configure(tool),
    );
    Ok(page)
}

fn home(store: &Store) -> Page {
    let mut page = Page::new(
        "Tools",
        "Select a tool and press Enter to install or configure it.",
    );
    for tool in Tool::ALL {
        let installations = store.installations(tool);
        let help = match tool {
            Tool::Nyxid => "Sign in with your browser or manage your NyxID account.",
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
    page.item("Guided setup", "Choose a client, model and project manually.", Action::Guided);
    page
}

fn tool_page(store: &Store, tool: Tool) -> Result<Page> {
    let nyx = Nyx::new(store)?;
    let settings = nyx.settings(tool)?;
    let installations = store.installations(tool);
    let installed = installations.available();
    let model = settings.current.as_ref().map(|r| &r.selection);
    let mut intro = if tool == Tool::Nyxid {
        format!("Deployment: {}", visible(&nyx.base))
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
    if !installed && tool != Tool::Nyxid {
        page.item(
            format!("Install {} for this user", tool.label()),
            "Install the official release for your user account so it can also be used from the terminal.",
            Action::Install(tool, false),
        );
    }
    if tool == Tool::Nyxid {
        let local_session = nyx.has_local_session();
        let from_env = nyx::using_env_token();
        if nyx.pending_challenge()?.is_some() {
            page.item(
                "Continue sign-in",
                "Open your existing sign-in request.",
                Action::Login(tool),
            );
        } else if !local_session && !from_env {
            page.item(
                "Sign in",
                "Open NyxID in your browser. We will install the NyxID CLI if needed.",
                Action::Login(tool),
            );
        }
        if local_session || from_env {
            let status = if from_env {
                "Using the token from NYXID_TOKEN."
            } else {
                "Saved NyxID sign-in on this device."
            };
            page.intro.push_str(&format!("\n{status}"));
            page.item(
                "Check sign-in status",
                "Check the saved credentials for this server.",
                Action::Verify,
            );
        }
        if !installed {
            page.item(
                "Install NyxID for this user",
                "Install the official NyxID CLI.",
                Action::Install(tool, false),
            );
        }
        if std::env::var_os("NYXID_BASE_URL").is_none_or(|v| v.is_empty()) {
            page.item(
                "Change deployment URL",
                "Connect this app to a different NyxID server.",
                Action::Deployment,
            );
        } else {
            page.intro
                .push_str("\nServer address comes from NYXID_BASE_URL.");
        }
        if local_session {
            page.item(
                "Sign out",
                "Revoke this app's NyxID sign-in for this server.",
                Action::Logout,
            );
        }
    } else {
        if installed && let Some(current) = settings.current {
            page.item(
                format!("Launch {}", tool.label()),
                format!(
                    "Connection instance: {}\nDeployment: {}\nExit the client to return here.",
                    visible(&current.selection.id),
                    visible(&nyx.base)
                ),
                Action::Launch(tool, current.snapshot_id),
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
        if nyx.pending_challenge().is_ok_and(|c| c.is_some()) {
            page.item(
                "Continue sign-in",
                "Open your existing sign-in request.",
                Action::Login(tool),
            );
        } else if nyx.token().is_err_and(|e| nyx::needs_sign_in(&e)) {
            page.item(
                "Sign in",
                "Open NyxID in your browser.",
                Action::Login(tool),
            );
        }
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
    let services = nyx.services(tool, all)?;
    let intro = match (all, services.is_empty()) {
        (false, true) => "No recommended connections. Try other connections or add a provider.",
        (true, true) => "No connections found. Add a provider to get started.",
        (true, false) => "Compatibility is not guaranteed. Check that the gateway supports this client.",
        (false, false) => "Select a connection by name and instance ID, then select or enter a model ID.",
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

fn models_page(store: &Store, tool: Tool, mut service: Rc<Service>) -> Result<Page> {
    let nyx = Nyx::new(store)?;
    let platform = service.id == nyx::PLATFORM_ID;
    // Keep the loaded catalog on this page only. Reopening the connection refreshes it.
    let (models, intro) = match nyx.models(Rc::make_mut(&mut service)) {
        Ok(models) if platform && models.is_empty() => (
            models,
            "No eligible NyxID platform models. Check account access or choose another connection.".into(),
        ),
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
        Err(error) if platform || nyx::needs_sign_in(&error) => return Err(error),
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
    if platform {
        page.item("Back", "Choose another connection.", Action::Back);
    } else {
        page.item(
            "Enter model ID",
            "Enter the full model ID from your provider.",
            Action::Manual(tool, service),
        );
    }
    Ok(page)
}

fn profiles_page(store: &Store, tool: Tool, focus: Option<&str>) -> Result<Page> {
    let (current, backup_error) = match store.snapshot_current(tool) {
        Ok(current) => (current, None),
        Err(error) => (None, Some(visible(error.to_string()))),
    };
    let names = store.profiles(tool)?;
    let intro = match backup_error {
        Some(reason) => format!("Could not back up current settings: {reason}. You can still choose a saved configuration."),
        None if current.is_some() => "Your current settings are backed up. Choose a saved configuration to use it once or apply it.".into(),
        None => "No global settings file yet. Choose a saved configuration or browse for a settings file.".into(),
    };
    let mut page = Page::new(format!("{} · Configuration profiles", tool.label()), intro);
    for name in current
        .iter()
        .chain(names.iter().filter(|n| Some(*n) != current.as_ref()))
    {
        let label = store.profile_label(tool, name)?;
        let title = if Some(name) == current.as_ref() {
            format!("Current settings  ·  {}", visible(label))
        } else {
            visible(label)
        };
        if focus == Some(name.as_str()) {
            page.selected = page.items.len();
        }
        page.item(
            title,
            "Choose how to use this configuration.",
            Action::Profile(tool, name.clone()),
        );
    }
    page.item(
        "Browse for a settings file",
        "Choose a file to add to your saved configurations.",
        Action::Browse(tool, std::env::current_dir()?, false),
    );
    Ok(page)
}

fn project_page(tool: Tool, snapshot: String, dir: PathBuf) -> Result<Page> {
    let dir = dir.canonicalize().context("Could not open the project folder")?;
    let mut page = Page::new(
        "Choose a project",
        format!("Folder: {}", dir.display().to_string().escape_debug()),
    );
    page.item(
        format!("Open here with {}", tool.label()),
        "Start the client in this folder with the selected model.",
        Action::OpenProject(tool, snapshot.clone(), crate::project::Project {
            directory: dir.clone(), repository: None,
        }),
    );
    page.item(
        "Clone a Git repository",
        "Clone into a new folder here using your Git credentials.",
        Action::CloneHere(tool, snapshot.clone(), dir.clone()),
    );
    if let Some(parent) = dir.parent() {
        page.item(
            "Parent folder",
            "Browse the enclosing folder.",
            Action::Folder(tool, snapshot.clone(), parent.into()),
        );
    }
    let mut folders = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() || (kind.is_symlink() && entry.path().is_dir()) {
            folders.push(entry.path());
        }
    }
    folders.sort();
    for folder in folders {
        let name = folder.file_name().unwrap_or_default().to_string_lossy();
        page.item(
            format!("{}/", name.escape_debug()),
            "Browse this folder.",
            Action::Folder(tool, snapshot.clone(), folder),
        );
    }
    Ok(page)
}

fn browse_page(tool: Tool, dir: &Path, all: bool) -> Result<Page> {
    let extension = if tool == Tool::Codex { "toml" } else { "json" };
    let mut page = Page::new(
        "Choose a settings file",
        format!("Folder: {}", visible(dir.display().to_string())),
    );
    if let Some(parent) = dir.parent() {
        page.item(
            "Parent folder",
            "Browse the enclosing folder.",
            Action::Browse(tool, parent.into(), all),
        );
    }
    let mut entries = Vec::new();
    for entry in
        std::fs::read_dir(dir).with_context(|| format!("Could not open {}", dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        let folder = kind.is_dir();
        if folder
            || ((kind.is_file() || kind.is_symlink())
                && (all
                    || path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case(extension))))
        {
            entries.push((!folder, path));
        }
    }
    entries.sort();
    for (file, path) in entries {
        let label = visible(path.file_name().unwrap_or_default().to_string_lossy());
        if file {
            page.item(
                label,
                "Import this file as a saved configuration.",
                Action::ImportFile(tool, path),
            );
        } else {
            page.item(
                format!("{label}/"),
                "Open this folder.",
                Action::Browse(tool, path, all),
            );
        }
    }
    if let Some(first_file) = page
        .items
        .iter()
        .position(|item| matches!(item.action, Action::ImportFile(..)))
    {
        page.selected = first_file;
    }
    let toggle = if all {
        format!("Show .{extension} files only")
    } else {
        "Show all files".into()
    };
    page.item(
        toggle,
        "Change which files are shown in this folder.",
        Action::Browse(tool, dir.into(), !all),
    );
    Ok(page)
}

fn profile_page(store: &Store, tool: Tool, name: String) -> Result<Page> {
    let mut page = Page::new(
        format!(
            "{} · {}",
            tool.label(),
            visible(store.profile_label(tool, &name)?)
        ),
        "Choose how to use these settings.",
    );
    if store.installations(tool).available() {
        page.item(
            "Launch once with this profile",
            "Use these settings for the next session only.",
            Action::LaunchProfile(tool, name.clone()),
        );
    }
    page.item(
        "Apply to global configuration",
        "Use these settings whenever you start this client. Your current settings will be backed up first.",
        Action::ApplyProfile(tool, name),
    );
    Ok(page)
}

struct App {
    automatic: bool,
    exit: i32,
    starting: bool,
    pages: Vec<Page>,
    feedback: String,
    failed: bool,
}

impl App {
    fn new(store: &Store) -> Self {
        Self::with_root(home(store), false)
    }
    fn with_root(root: Page, starting: bool) -> Self {
        Self {
            automatic: false,
            exit: 0,
            starting,
            pages: vec![root],
            feedback: String::new(),
            failed: false,
        }
    }
    fn current(&self) -> &Page {
        self.pages.last().expect("home page")
    }
    fn current_mut(&mut self) -> &mut Page {
        self.pages.last_mut().expect("home page")
    }
    // A QR overlay shares the request of the form directly underneath it.
    fn waiting(&self) -> Option<usize> {
        let mut i = self.pages.len() - 1;
        if self.current().qr.is_some() && self.current().refresh.is_none() {
            i = i.checked_sub(1)?;
        }
        self.pages[i].refresh.as_ref().map(|_| i)
    }
    fn reset_tool(&mut self, store: &Store, tool: Tool) -> Result<()> {
        if self.starting {
            let mut page = clients_page(store);
            page.selected = page
                .items
                .iter()
                .position(|item| matches!(item.action, Action::Client(t) if t == tool))
                .unwrap_or_default();
            self.pages = vec![page];
            return Ok(());
        }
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

struct QrView {
    url: String,
    code: Option<String>,
    needs_code: bool,
    image: Option<String>,
    manual: Option<(String, String)>,
    url_page: usize,
}

impl QrView {
    fn new(address: &str, challenge: Option<&nyx::Challenge>) -> Result<Self> {
        let url = nyx::browser_url(address)?;
        let needs_code = challenge.is_some_and(|c| {
            !url.query_pairs().any(|(k, v)| matches!(k.as_ref(), "user_code" | "code") && v == c.code)
        });
        // Both targets come from the issuer. Never shorten a signed URL or drop grant parameters.
        let manual = challenge
            .and_then(|c| c.manual_url.as_deref())
            .and_then(|s| nyx::browser_url(s).ok())
            .and_then(|s| Some((s.to_string(), Page::qr_image(s.as_str()).ok()?)));
        Ok(Self {
            image: Page::qr_image(url.as_str()).ok(),
            url: url.into(),
            code: challenge.map(|c| visible(&c.code)),
            needs_code,
            manual,
            url_page: 0,
        })
    }

    // URL serialization is ASCII. Use entire rows to keep the text selectable.
    fn url_slice(&self, area: Rect) -> Option<(&str, bool)> {
        let size = usize::from(area.width) * usize::from(area.height - 2);
        let pages = self.url.len().div_ceil(size);
        let page = self.url_page % (pages + 1);
        let start = page.checked_sub(1)? * size;
        Some((&self.url[start..(start + size).min(self.url.len())], page < pages))
    }
}

struct SignInLayout<'a> {
    text: Rect,
    link: Rect,
    label: &'a str,
    qr: Option<(&'a str, Rect)>,
    manual: Option<&'a str>,
}

fn sign_in_layout(area: Rect, view: &QrView) -> SignInLayout<'_> {
    let mut text = area.inner(Margin {
        horizontal: 1,
        vertical: 0,
    });
    let full_width = text.width;
    let fits = |image: &str| {
        let w = image.lines().next()?.chars().count() as u16;
        let h = image.lines().count() as u16;
        // Dense1x2 includes a four-module quiet zone. Reserve it on every side.
        (w + 23 <= text.width && h <= text.height)
            .then(|| Rect::new(text.right() - w, text.bottom() - h, w, h))
    };
    let mut manual = None;
    let qr = view.image.as_deref().and_then(|s| Some((s, fits(s)?))).or_else(|| {
        let (url, image) = view.manual.as_ref()?;
        let rect = fits(image)?;
        manual = Some(url.as_str());
        Some((image.as_str(), rect))
    });
    if let Some((_, rect)) = qr {
        text.width -= rect.width + 2;
    }
    // Keep a short URL on one line above the symbol when there is room to copy it.
    let width = if qr.is_some_and(|(_, rect)| rect.y >= text.y + 3)
        && view.url.len() <= usize::from(full_width)
    {
        full_width
    } else {
        text.width
    };
    let rows = text.height.saturating_sub(if qr.is_some() { 10 } else { 7 }).max(1);
    let label = if view.url.len() > usize::from(width) * usize::from(rows) {
        "Open full link"
    } else {
        &view.url
    };
    let link = Rect::new(text.x, text.y + 2, width, wrapped_height(label, width));
    SignInLayout { text, link, label, qr, manual }
}

fn click_sign_in(page: &Page, area: Rect, mouse: MouseEvent) -> Option<Action> {
    let challenge = page.sign_in.as_ref()?;
    let view = page.qr.as_ref()?;
    if mouse.kind != MouseEventKind::Down(MouseButton::Left) || !page.capture_sign_in_mouse(area) {
        return None;
    }
    let layout = sign_in_layout(area, view);
    let link = layout.link;
    if !link.contains((mouse.column, mouse.row).into()) {
        return None;
    }
    let offset = usize::from(mouse.row - link.y) * usize::from(link.width)
        + usize::from(mouse.column - link.x);
    (offset < layout.label.len()).then(|| open_link(challenge, &challenge.url))
}

fn render_qr(frame: &mut Frame, app: &App, view: &QrView) {
    let page = app.current();
    let area = frame.area();
    let accent = Style::default().fg(ACCENT);
    if let Some((url, more)) = view.url_slice(area) {
        let title = view.code.as_ref().map_or_else(|| "Full URL".into(), |s| format!("Code: {s}"));
        frame.render_widget(Paragraph::new(title).style(accent), Rect::new(0, 0, area.width, 1));
        frame.render_widget(
            Paragraph::new(url).wrap(Wrap { trim: false }),
            Rect::new(0, 1, area.width, area.height - 2),
        );
        let hint = if more { "u  Next page" } else { "u  Back" };
        frame.render_widget(Paragraph::new(hint).style(accent), Rect::new(0, area.bottom() - 1, area.width, 1));
        return;
    }
    let SignInLayout { text, link, label, qr, manual } = sign_in_layout(area, view);
    if let Some((image, rect)) = qr {
        frame.render_widget(
            Paragraph::new(image).style(
                Style::default().fg(Color::Rgb(0, 0, 0)).bg(Color::Rgb(255, 255, 255)),
            ),
            rect,
        );
    }
    let row = |y| Rect::new(text.x, y, text.width, 1);
    let title = if app.failed && text.height == 6 {
        Paragraph::new("Sign-in issue").style(Style::default().fg(Color::LightRed))
    } else {
        Paragraph::new(page.title.as_str()).style(accent.add_modifier(Modifier::BOLD))
    };
    frame.render_widget(title, row(text.y));
    if let Some(code) = &view.code {
        frame.render_widget(Paragraph::new(format!("Code: {code}")), row(text.y + 1));
    }
    let interactive = page.sign_in.is_some();
    let style = if interactive { accent.add_modifier(Modifier::UNDERLINED) } else { accent };
    frame.render_widget(Paragraph::new(label).style(style).wrap(Wrap { trim: false }), link);
    let mut y = link.bottom();
    if qr.is_some() && (manual.is_some() || view.needs_code || interactive) {
        let hint = if manual.is_some() || view.needs_code {
            "Scan, then enter code"
        } else {
            "Scan QR code or click"
        };
        frame.render_widget(Paragraph::new(hint), row(y));
        y += 1;
    }
    if let Some(url) = manual {
        let lines = wrapped_height(url, text.width);
        if y + lines + 6 <= text.bottom() {
            frame.render_widget(
                Paragraph::new(url).wrap(Wrap { trim: false }),
                Rect::new(text.x, y, text.width, lines),
            );
            y += lines;
        }
    }
    if interactive {
        frame.render_widget(Paragraph::new("o  Open browser"), row(y));
        let resume = if text.width < 23 { "Auto check / Enter" } else { "Auto check · Enter now" };
        frame.render_widget(Paragraph::new(resume).style(accent), row(y + 1));
        y += 2;
    } else if page.refresh.is_some() {
        frame.render_widget(Paragraph::new("Save in your browser"), row(y));
        frame.render_widget(Paragraph::new("Auto refresh · o Open").style(accent), row(y + 1));
        y += 2;
    } else {
        frame.render_widget(Paragraph::new("Enter / Esc back"), row(y));
        y += 1;
    }
    let has_manual = page.sign_in.as_ref().is_some_and(|c| c.manual_url.is_some());
    let url_hint = if has_manual && y + 3 >= text.bottom() {
        "u Full URL  m Link"
    } else {
        "u  Full URL"
    };
    frame.render_widget(Paragraph::new(url_hint), row(y));
    y += 1;
    if has_manual && y + 2 < text.bottom() {
        frame.render_widget(Paragraph::new("m  Manual sign-in"), row(y));
        y += 1;
    }
    if qr.is_none() && y + 2 < text.bottom() && view.image.is_some() {
        frame.render_widget(Paragraph::new("Enlarge for QR"), row(y));
        y += 1;
    }
    if y + 1 < text.bottom() {
        frame.render_widget(Paragraph::new("q  Quit"), row(y));
        y += 1;
    }
    frame.render_widget(
        Paragraph::new(app.feedback.as_str())
            .style(Style::default().fg(if app.failed { Color::LightRed } else { Color::Green }))
            .wrap(Wrap { trim: false }),
        Rect::new(text.x, y, text.width, text.bottom().saturating_sub(y)),
    );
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
    if let Some(view) = &page.qr {
        return render_qr(frame, app, view);
    }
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
    if let Some((_, value)) = &page.input {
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
        let items: Vec<_> = page.visible_items().collect();
        let title = match &page.filter {
            Some(query) if !items.first().is_some_and(|item| item.filterable()) => {
                format!("No matches  /{query}▏")
            }
            Some(query) => format!("Filter  /{query}▏"),
            None if page.can_filter() => "Actions  / filter".into(),
            None => "Actions".into(),
        };
        let list = List::new(items.iter().map(|i| ListItem::new(i.title.as_str())))
            .block(box_block(&title))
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
            && let Some(item) = items.get(page.selected)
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
    let keys = if page.input.is_some() {
        "Enter save  Esc back  Ctrl-U clear"
    } else if page.filter.is_some() {
        "Esc clear filter  ↑↓ move  Enter select"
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
    mouse: bool,
}

impl Screen {
    fn new() -> Result<Self> {
        let mut screen = Self {
            terminal: Terminal::new(CrosstermBackend::new(io::stdout()))?,
            mode: TerminalMode::Original,
            mouse: false,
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
            let mouse = self.capture_mouse(false);
            let raw = disable_raw_mode();
            let screen = execute!(
                self.terminal.backend_mut(),
                DisableBracketedPaste,
                Show,
                LeaveAlternateScreen
            );
            raw?;
            screen?;
            mouse?;
            self.mode = TerminalMode::Original;
        }
        Ok(())
    }
    fn capture_mouse(&mut self, enable: bool) -> Result<()> {
        if self.mouse != enable {
            if enable {
                self.mouse = true;
                execute!(self.terminal.backend_mut(), EnableMouseCapture)?;
            } else {
                execute!(self.terminal.backend_mut(), DisableMouseCapture)?;
                self.mouse = false;
            }
        }
        Ok(())
    }
    fn draw(&mut self, app: &App) -> Result<()> {
        let area = self.terminal.get_frame().area();
        self.capture_mouse(app.current().capture_sign_in_mouse(area))?;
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
        "Sign in to NyxID",
        format!(
            "If the browser asks, enter this code: {}\nSign-in page: {}\nWaiting for browser approval. This screen updates automatically.",
            visible(&challenge.code),
            visible(&challenge.url)
        ),
    );
    page.item(
        "Continue sign-in",
        "Check whether you have approved access.",
        Action::Resume(tool, challenge.request_id.clone()),
    );
    page.item(
        "Open browser",
        "Reopen your current sign-in request.",
        open_link(&challenge, &challenge.url),
    );
    let qr = Action::Qr(challenge.url.clone(), Some(Rc::new(challenge.clone())));
    if let Some(manual) = challenge.manual_url {
        page.item(
            "Open manual sign-in page",
            format!("If the first link fails, enter the code at {}", visible(&manual)),
            Action::OpenAuthorization(manual, challenge.request_id),
        );
    }
    page.item(
        "Show QR code",
        "Open the sign-in page on your phone. Enter the code if prompted.",
        qr,
    );
    page
}

fn authorization_feedback(app: &mut App, opened: bool) {
    if app.current().sign_in.is_some() && !opened {
        app.message(
            "Could not open the browser. Scan the QR code or open the link manually.",
            true,
        );
        return;
    }
    app.current_mut().selected = usize::from(!opened);
    if opened {
        app.message(
            "Approve access in your browser. This screen updates automatically.",
            false,
        );
    } else {
        form_feedback(app, false);
    }
}

fn form_page(tool: Tool, url: &str) -> Page {
    let mut page = Page::new(
        "Enter provider credentials",
        format!(
            "Connection URL: {}\nSave in the browser. Connections refresh automatically.",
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
        Action::OpenForm(url.into()),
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
        app.message(
            "Could not open the browser. Copy the URL above or select Show QR code.",
            true,
        );
    }
}

pub fn open_browser(address: &str) -> Result<()> {
    let url = nyx::browser_url(address)?;
    let program = match std::env::var_os("NYX_LLM_BROWSER_DIR") {
        Some(dir) => PathBuf::from(dir).join("xdg-open"),
        None if cfg!(target_os = "macos") => PathBuf::from("open"),
        None => PathBuf::from("xdg-open"),
    };
    let result = Command::new(program)
        .arg(url.as_str())
        .env_remove("NYXID_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("Could not open the browser. Open the URL above manually")?;
    ensure!(
        result.success(),
        "The browser did not open. Open the URL above manually"
    );
    Ok(())
}

fn busy(action: &Action) -> Option<&'static str> {
    match action {
        Action::Automatic => Some("Finding your client and model…"),
        Action::Install(..) => {
            Some("Installing the official tool. The installer will use this terminal…")
        }
        Action::Login(_) => Some("Opening NyxID sign-in…"),
        Action::Resume(..) => Some("Checking for browser approval…"),
        Action::Client(_) | Action::Configure(_) => {
            Some("Loading your account and compatible connections…")
        }
        Action::Connect(..) => Some("Preparing the provider connection page…"),
        Action::Models(..) => Some("Loading models for this connection…"),
        Action::Verify | Action::Logout => Some("Checking account status…"),
        Action::OpenAuthorization(..) => Some("Opening the browser…"),
        Action::Launch(..) | Action::LaunchProfile(..) => Some("Starting the client…"),
        _ => None,
    }
}

fn confirmation(store: &Store, action: &Action) -> Result<Option<Page>> {
    let (title, impact, proceed) = match action {
        Action::Logout => (
            "Sign out of NyxID?".to_owned(),
            format!(
                "Revoke this app's saved sign-in for {}. To reconnect with the browser, you will need to approve access again.",
                Nyx::new(store)?.base
            ),
            "Sign out",
        ),
        Action::ApplyProfile(tool, name) => (
            format!("Replace {} settings?", tool.label()),
            format!(
                "Make {} the default settings for {}. Your previous settings are backed up first.",
                visible(store.profile_label(*tool, name)?),
                tool.label()
            ),
            "Apply settings",
        ),
        Action::Restore(tool, id) => {
            let settings = Nyx::new(store)?.settings(*tool)?;
            let previous = settings
                .history
                .iter()
                .find(|revision| revision.snapshot_id == *id)
                .context("This model is no longer in your history. Reopen the model history.")?;
            (
                format!("Restore {} model?", tool.label()),
                format!(
                    "Future launches will use {} on {} ({}). The current selection will be saved in history.",
                    visible(&previous.selection.model),
                    visible(&previous.selection.name),
                    visible(&previous.selection.id)
                ),
                "Restore model",
            )
        }
        Action::Select(tool, service, model) => {
            let nyx = Nyx::new(store)?;
            let Some(current) = nyx.settings(*tool)?.current else {
                return Ok(None);
            };
            let next = nyx.selection(service, model)?;
            if current.selection == next {
                return Ok(None);
            }
            (
                format!("Switch {} model?", tool.label()),
                format!(
                    "Switch from {} on {} ({}) to {} on {} ({}) for future launches.",
                    visible(&current.selection.model),
                    visible(&current.selection.name),
                    visible(&current.selection.id),
                    visible(model),
                    visible(&service.name),
                    visible(&service.id)
                ),
                "Switch model",
            )
        }
        Action::Install(tool, true) => (
            format!("Update {}?", tool.label()),
            format!(
                "Update the shared {} installation used by your terminals.",
                tool.label()
            ),
            "Update tool",
        ),
        Action::Auto(tool, true) => (
            format!("Enable updates for {}?", tool.label()),
            "This app will periodically update the shared installation when you launch it.".into(),
            "Enable auto-update",
        ),
        Action::SetBase(new) => (
            "Change NyxID server?".to_owned(),
            format!(
                "Switch from {} to {}. Connections and sign-in are stored separately for each server.",
                Nyx::new(store)?.base,
                visible(new)
            ),
            "Change server",
        ),
        _ => return Ok(None),
    };
    let mut page = Page::new(title, impact);
    page.item("Cancel", "Return to the previous screen.", Action::Back);
    page.item(
        proceed,
        "Confirm this change.",
        Action::Confirmed(Box::new(action.clone())),
    );
    Ok(Some(page))
}

fn default_client(store: &Store, nyx: &Nyx) -> Result<Tool> {
    let clients = [Tool::Codex, Tool::Claude, Tool::Agy];
    let mut preferred = None;
    for tool in clients {
        if nyx.settings(tool)?.current.is_some() {
            return Ok(tool);
        }
        if preferred.is_none() && store.installations(tool).available() {
            preferred = Some(tool);
        }
    }
    nyx.automatic_client(preferred.unwrap_or(Tool::Codex))
}

// A key pressed while a synchronous network request was in flight must not
// be delivered to a client the user was trying to cancel.
fn cancelled() -> Result<bool> {
    while event::poll(Duration::ZERO)? {
        if let Event::Key(key) = event::read()?
            && (matches!(key.code, KeyCode::Esc | KeyCode::Char('q'))
                || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn start_client(app: &mut App, screen: &mut Screen, store: &Store, tool: Tool,
                selection: crate::state::Selection) -> Result<bool> {
    if cancelled()? {
        return Ok(false);
    }
    ensure!(Nyx::new(store)?.base == selection.base, "NyxID deployment changed. Restart to use it.");
    store.select_initial(tool, selection.clone())?;
    let current = Nyx::new(store)?.settings(tool)?.current
        .filter(|r| r.selection == selection)
        .context("The model changed in another terminal. Restart to use it.")?;
    if !store.installations(tool).available() {
        screen.handoff(|| store.install(tool, false))?;
    }
    app.exit = screen.handoff(|| {
        println!("Starting {} with {} via {}.", tool.label(), visible(selection.model), visible(selection.name));
        launch::run(store, tool, &[], Some(&current.snapshot_id), None)
    })?;
    Ok(false)
}

fn approval_page(nyx: &Nyx, challenge: nyx::Challenge, tool: Tool, qr: bool) -> Result<Page> {
    let wait = Waiting::Approval(tool, challenge.request_id.clone());
    let mut page = if qr { sign_in_page(challenge)? } else { authorization_page(tool, challenge) };
    page.watch(&nyx.base, wait);
    Ok(page)
}

fn provider_page(nyx: &Nyx, tool: Tool, upstream: Upstream, automatic: bool) -> Result<(Page, bool)> {
    let before = if automatic { Vec::new() } else {
        nyx.services(tool, false)?.into_iter().map(|s| s.id).collect()
    };
    let link = nyx.connect_link(tool, upstream)?;
    let mut page = form_page(tool, &link.url);
    if automatic {
        page.title = format!("Connect {}", tool.label());
        page.qr = Some(QrView::new(&link.url, None)?);
    }
    page.watch(&nyx.base, Waiting::Provider(tool, upstream, link.id, before));
    Ok((page, open_browser(&link.url).is_ok()))
}

fn refresh_provider(app: &mut App, screen: &mut Screen, store: &Store, index: usize) -> Result<bool> {
    let nyx = Nyx::new(store)?;
    let refresh = app.pages[index].refresh.as_ref().unwrap();
    ensure!(nyx.base == refresh.base, "NyxID deployment changed. Reopen the operation.");
    let Waiting::Provider(tool, upstream, id, before) = &refresh.kind else { unreachable!() };
    let tool = *tool;
    let mut connected = None;
    if let Some(id) = id {
        match nyx.link_status(id)? {
            nyx::LinkStatus::Pending => return Ok(true),
            nyx::LinkStatus::Cancelled => {
                app.pages.truncate(index);
                anyhow::bail!("The connection was cancelled in your browser.");
            }
            nyx::LinkStatus::Expired => {
                let renewals = refresh.renewals;
                let upstream = *upstream;
                app.pages.truncate(index);
                ensure!(renewals < 3, "Connection links expired. Restart when ready.");
                let (mut page, _) = provider_page(&nyx, tool, upstream, app.automatic)?;
                page.refresh.as_mut().unwrap().renewals = renewals + 1;
                app.pages.push(page);
                app.message("Link expired. Use the new page or QR code.", false);
                return Ok(true);
            }
            nyx::LinkStatus::Completed(instance) => connected = instance,
        }
    }
    if app.automatic {
        if let Some(selection) = nyx.automatic_for(tool, connected.as_deref())? {
            app.pages.truncate(index);
            return start_client(app, screen, store, tool, selection);
        }
        if id.is_some() {
            app.message("Saved. Waiting for access to the new connection…", false);
        }
    } else if id.is_some() || nyx.services(tool, false)?.iter().any(|s| !before.contains(&s.id)) {
        return apply(app, screen, store, Action::Configure(tool));
    }
    Ok(true)
}

fn dispatch(app: &mut App, screen: &mut Screen, store: &Store, action: Action) -> Result<bool> {
    // Only restart work that stopped at the credential boundary. In particular,
    // never repeat installation, browser approval, or a client process.
    let retry = match &action {
        Action::Automatic | Action::Client(_) | Action::Configure(_) | Action::OtherConnections(_)
        | Action::Models(..) | Action::Connect(..) | Action::Verify
        | Action::Launch(..) | Action::OpenProject(..) => action.clone(),
        Action::Install(tool, false) if app.starting => Action::Client(*tool),
        _ => return apply(app, screen, store, action),
    };
    match apply(app, screen, store, action) {
        Err(error) if screen.mode == TerminalMode::Fullscreen && nyx::needs_sign_in(&error) => {
            let nyx = Nyx::new(store)?;
            let challenge = screen.handoff(|| nyx.login())?;
            if app.automatic {
                let _ = open_browser(&challenge.url);
            }
            let mut page = approval_page(&nyx, challenge, Tool::Nyxid, true)?;
            page.after_login = Some((nyx.base, retry));
            app.pages.push(page);
            Ok(true)
        }
        outcome => outcome,
    }
}

fn apply(app: &mut App, screen: &mut Screen, store: &Store, action: Action) -> Result<bool> {
    app.message("", false);
    let action = match action {
        Action::Confirmed(action) => {
            app.pages.pop();
            *action
        }
        action => {
            if let Some(page) = confirmation(store, &action)? {
                app.pages.push(page);
                return Ok(true);
            }
            action
        }
    };
    if let Some(message) = busy(&action) {
        app.message(message, false);
        screen.draw(app)?;
        app.message("", false);
    }
    match action {
        Action::Automatic => {
            let nyx = Nyx::new(store)?;
            let tool = default_client(store, &nyx)?;
            if let Some(selection) = nyx.automatic(tool)? {
                return start_client(app, screen, store, tool, selection);
            }
            let (page, opened) = provider_page(&nyx, tool, Upstream::Official, true)?;
            app.pages.push(page);
            form_feedback(app, opened);
        }
        Action::Guided => {
            let nyx = Nyx::new(store)?;
            let page = match nyx.token() {
                Ok(_) => clients_page(store),
                Err(e) if nyx::needs_sign_in(&e) =>
                    approval_page(&nyx, screen.handoff(|| nyx.login())?, Tool::Nyxid, true)?,
                Err(e) => return Err(e),
            };
            app.starting = true;
            app.pages = vec![page];
        }
        Action::Refresh => {
            let Some(index) = app.waiting() else { return Ok(true) };
            return refresh_provider(app, screen, store, index);
        }
        Action::Confirmed(_) => unreachable!("confirmation actions are unwrapped before execution"),
        Action::Quit => return Ok(false),
        Action::Back => {
            if app.automatic || app.pages.len() == 1 {
                return Ok(false);
            }
            app.pages.pop();
        }
        Action::Client(tool) => {
            app.pages.push(client_page(
                store,
                tool,
                store.installations(tool).available(),
            )?);
        }
        Action::Saved(tool, snapshot) => {
            app.pages
                .push(project_page(tool, snapshot, std::env::current_dir()?)?);
        }
        Action::Tool(tool) => {
            app.pages.push(tool_page(store, tool)?);
            if tool != Tool::Nyxid
                && let Err(error) = store.snapshot_current(tool)
            {
                app.message(
                    format!(
                        "Could not back up current settings: {}",
                        visible(error.to_string())
                    ),
                    true,
                );
            }
        }
        Action::Install(tool, update) => {
            screen.handoff(|| store.install(tool, update))?;
            app.reset_tool(store, tool)?;
            if app.starting {
                app.pages.push(client_page(store, tool, true)?);
            }
            app.message(format!("{} is ready.", tool.label()), false);
        }
        Action::Login(tool) => {
            let nyx = Nyx::new(store)?;
            let challenge = screen.handoff(|| {
                println!("Opening NyxID sign-in…");
                nyx.login()
            })?;
            if app.current().after_login.is_some() {
                let mut page = approval_page(&nyx, challenge, tool, true)?;
                page.after_login = app.current_mut().after_login.take();
                *app.current_mut() = page;
                return Ok(true);
            }
            if app.starting {
                app.pages = vec![approval_page(&nyx, challenge, tool, true)?];
                return Ok(true);
            }
            app.pages.push(approval_page(&nyx, challenge.clone(), tool, false)?);
            authorization_feedback(app, open_browser(&challenge.url).is_ok());
        }
        Action::OpenAuthorization(url, id) => {
            ensure!(
                Nyx::new(store)?.pending_challenge()?.is_some_and(|c| {
                    c.request_id == id && (c.url == url || c.manual_url.as_deref() == Some(&url))
                }),
                "This device request is no longer pending. Reopen sign-in."
            );
            authorization_feedback(app, open_browser(&url).is_ok());
        }
        Action::Qr(url, code) => app.pages.push(Page::qr(&url, code.as_deref())?),
        Action::Resume(tool, id) => {
            let nyx = Nyx::new(store)?;
            let index = app.waiting().context("No sign-in is pending")?;
            let wait = app.pages[index].refresh.as_ref().unwrap();
            ensure!(wait.base == nyx.base, "NyxID deployment changed. Reopen the operation.");
            let renewals = wait.renewals;
            let result = nyx.resume_once(&id);
            if app.automatic && cancelled()? {
                return Ok(false);
            }
            if result.as_ref().is_err_and(|e| e.is::<nyx::SignInPending>()) {
                app.message("Waiting for approval. Checking again automatically…", false);
                return Ok(true);
            }
            app.pages.truncate(index + 1);
            if let Err(error) = result {
                if error.is::<nyx::SignInExpired>() {
                    let qr = app.current().sign_in.is_some();
                    let after = app.current_mut().after_login.take();
                    *app.current_mut() = retry_sign_in();
                    app.current_mut().after_login = after;
                    ensure!(renewals < 3, "The sign-in codes expired. Restart when ready.");
                    let challenge = nyx.renew(&id)?;
                    if app.automatic || !qr {
                        let _ = open_browser(&challenge.url);
                    }
                    let mut page = approval_page(&nyx, challenge, tool, qr)?;
                    page.refresh.as_mut().unwrap().renewals = renewals + 1;
                    page.after_login = app.current_mut().after_login.take();
                    *app.current_mut() = page;
                    app.message("Code expired. Use the new link or QR code.", false);
                    return Ok(true);
                }
                // A denied or expired request has no usable link. Retryable failures keep it.
                if nyx.pending_challenge()?.is_none_or(|c| c.request_id != id) {
                    if let Some(next) = app.current_mut().after_login.take() {
                        *app.current_mut() = retry_sign_in();
                        app.current_mut().after_login = Some(next);
                        return Err(error);
                    }
                    if app.starting {
                        app.pages = vec![retry_sign_in()];
                        return Err(error);
                    }
                    app.reset_tool(store, tool)?;
                    let page = app.current_mut();
                    if let Some(index) = page
                        .items
                        .iter()
                        .position(|item| matches!(item.action, Action::Login(_)))
                    {
                        page.selected = index;
                    }
                }
                return Err(error);
            }
            if let Some((base, next)) = app.current_mut().after_login.take() {
                app.pages.pop();
                ensure!(base == Nyx::new(store)?.base, "NyxID deployment changed. Reopen the operation.");
                return apply(app, screen, store, next);
            }
            app.reset_tool(store, tool)?;
            if tool != Tool::Nyxid {
                app.pages.push(services_page(store, tool, false)?);
            }
            app.message("Signed in to NyxID.", false);
        }
        Action::Verify => {
            Nyx::new(store)?.check_sign_in()?;
            app.message("NyxID confirmed your sign-in.", false);
        }
        Action::Logout => {
            let result = Nyx::new(store)?.logout()?;
            app.reset_tool(store, Tool::Nyxid)?;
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
            let (page, opened) = provider_page(&Nyx::new(store)?, tool, upstream, false)?;
            app.pages.push(page);
            form_feedback(app, opened);
        }
        Action::OpenForm(url) => form_feedback(app, open_browser(&url).is_ok()),
        Action::Models(tool, service) => app.pages.push(models_page(store, tool, service)?),
        Action::Manual(tool, service) => app.pages.push(Page::form(
            "Enter model ID",
            "Enter the full model ID from your provider and press Enter to apply it.",
            Field::Model(tool, service),
            String::new(),
        )),
        Action::Select(tool, service, model) => {
            ensure!(!model.is_empty(), "Enter a model ID");
            let nyx = Nyx::new(store)?;
            let value = nyx.selection(&service, &model)?;
            store.select(tool, value.clone())?;
            app.reset_tool(store, tool)?;
            if app.starting {
                let saved = nyx
                    .settings(tool)?
                    .current
                    .filter(|revision| revision.selection == value)
                    .context("The saved model changed. Choose the client again")?;
                app.pages.push(project_page(
                    tool,
                    saved.snapshot_id,
                    std::env::current_dir()?,
                )?);
            }
            app.message(format!("Applied model {}.", visible(model)), false);
        }
        Action::History(tool) => {
            let history = Nyx::new(store)?.settings(tool)?.history;
            let mut page = Page::new(
                "Restore a previous model",
                "Select a saved configuration to use it again.",
            );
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
            store.restore(tool, &Nyx::new(store)?.base, &id)?;
            app.reset_tool(store, tool)?;
            app.message("Restored the selected model.", false);
        }
        Action::Folder(tool, id, dir) => *app.current_mut() = project_page(tool, id, dir)?,
        Action::CloneHere(tool, id, dir) => {
            app.pages.push(Page::form(
                "Clone a Git repository",
                "Enter an HTTPS or SSH URL. Git uses your credentials. Omit passwords and tokens.",
                Field::Repository(tool, id, dir),
                String::new(),
            ));
        }
        Action::CloneName(tool, id, dir, address) => {
            let name = crate::project::repository_name(&address)?.to_owned();
            app.pages.push(Page::form(
                "New folder name",
                &format!("Clone into {} and launch {}. Ctrl-U clears the name.", dir.display().to_string().escape_debug(), tool.label()),
                Field::Destination(tool, id, dir, address),
                name,
            ));
        }
        Action::OpenProject(tool, id, project) => {
            ensure!(!project.directory.as_os_str().is_empty(), "Enter a single new folder name");
            let status = screen.handoff(|| launch::run(store, tool, &[], Some(&id), Some(&project)))?;
            app.reset_tool(store, tool)?;
            app.message(format!("{} exited with status {status}.", tool.label()), status != 0);
        }
        Action::Launch(tool, displayed) => {
            let result = screen.handoff(|| launch::run(store, tool, &[], Some(&displayed), None));
            app.reset_tool(store, tool)?;
            let status = result?;
            app.message(
                format!("{} exited with status {status}.", tool.label()),
                status != 0,
            );
        }
        Action::Profiles(tool) => app.pages.push(profiles_page(store, tool, None)?),
        Action::Browse(tool, dir, all) => {
            let page = browse_page(tool, &dir, all)?;
            if app.current().title == "Choose a settings file" {
                *app.current_mut() = page;
            } else {
                app.pages.push(page);
            }
        }
        Action::ImportFile(tool, path) => {
            if path.is_dir() {
                *app.current_mut() = browse_page(tool, &path, false)?;
            } else {
                let name = store.import_from_path(tool, &path)?;
                app.show_profiles(store, tool, Some(&name))?;
                app.message(
                    format!(
                        "Imported {}.",
                        visible(path.file_name().unwrap_or_default().to_string_lossy())
                    ),
                    false,
                );
            }
        }
        Action::Profile(tool, name) => app.pages.push(profile_page(store, tool, name)?),
        Action::ApplyProfile(tool, name) => {
            let backup = store.apply_profile(tool, &name)?;
            app.show_profiles(store, tool, Some(&backup))?;
            app.message(
                format!(
                    "Applied {}. To undo, choose the selected backup.",
                    visible(store.profile_label(tool, &name)?)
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

pub fn start(store: &Store) -> Result<i32> {
    let mut app = App::with_root(Page::new("Nyx LLM", "Preparing your project…"), false);
    app.automatic = true;
    interact(store, app)
}

pub fn run(store: &Store) -> Result<i32> {
    interact(store, App::new(store))
}

fn interact(store: &Store, mut app: App) -> Result<i32> {
    let mut screen = Screen::new()?;
    if app.automatic && !dispatch(&mut app, &mut screen, store, Action::Automatic)? {
        screen.leave()?;
        return Ok(app.exit);
    }
    loop {
        screen.draw(&app)?;
        let mut due = None;
        if let Some(index) = app.waiting() {
            let wait = app.pages[index].refresh.as_ref().unwrap();
            if !event::poll(wait.next.saturating_duration_since(Instant::now()))? {
                due = Some(match &wait.kind {
                    Waiting::Approval(tool, id) => Action::Resume(*tool, id.clone()),
                    Waiting::Provider(..) => Action::Refresh,
                });
            }
        }
        let action = if due.is_some() {
            due
        } else {
            match event::read()? {
                Event::Key(key) => app.current_mut().key(key),
                Event::Mouse(mouse) if screen.mouse => {
                    click_sign_in(app.current(), screen.terminal.get_frame().area(), mouse)
                }
                Event::Paste(text) => {
                    app.current_mut().paste(&text);
                    None
                }
                _ => None,
            }
        };
        if let Some(action) = action {
            let check = matches!(action, Action::Refresh | Action::Resume(..));
            let result = dispatch(&mut app, &mut screen, store, action);
            if check && let Some(index) = app.waiting() {
                let wait = app.pages[index].refresh.as_mut().unwrap();
                if result.as_ref().is_err_and(|e| e.is::<nyx::TemporaryReadFailure>()) && wait.failures < 3 {
                    wait.failures += 1;
                    wait.next = Instant::now() + wait.kind.interval() * (1 << wait.failures);
                    app.message("Connection interrupted. Retrying automatically…", false);
                    continue;
                }
                if result.is_err() && matches!(wait.kind, Waiting::Provider(..)) {
                    app.pages[index].refresh = None;
                } else {
                    wait.failures = 0;
                    wait.next = Instant::now() + wait.kind.interval();
                }
            }
            match result {
                Ok(false) => break,
                Ok(true) => {}
                Err(error) if screen.mode != TerminalMode::Fullscreen => return Err(error),
                Err(error) if app.automatic => return Err(error),
                Err(error) if error.is::<nyx::SignInRejected>() && nyx::using_env_token() => {
                    app.message("NyxID rejected NYXID_TOKEN. Update it or unset it to use browser sign-in.", true);
                }
                Err(error) => app.message(visible(format!("{error:#}")), true),
            }
        }
    }
    screen.leave()?;
    Ok(app.exit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn start_keeps_qr_click_and_keys_on_the_same_request() -> Result<()> {
        let url =
            "https://id.example/device?user_code=NX-1234&key_source=new&scopes=read,write,proxy";
        let page = sign_in_page(nyx::Challenge {
            url: url.into(),
            manual_url: Some("https://id.example/manual".into()),
            code: "NX-1234".into(),
            request_id: "original".into(),
        })?;
        let mut app = App::with_root(page, true);
        for (w, h, show_qr) in [(80, 24, true), (38, 10, false), (20, 6, false)] {
            let mut term = Terminal::new(TestBackend::new(w, h))?;
            term.draw(|frame| render(frame, &app))?;
            let cells = &term.backend().buffer().content;
            let displayed: String = cells.iter().map(|c| c.symbol()).collect();
            assert!(displayed.contains("NX-1234") && displayed.contains("Enter"));
            assert!(displayed.contains("Open browser") && !displayed.contains("original"));
            let area = Rect::new(0, 0, w, h);
            let layout = sign_in_layout(area, app.current().qr.as_ref().unwrap());
            assert_eq!(layout.qr.is_some(), show_qr);
            assert_eq!(decoded_qr(term.backend().buffer()).as_deref(), show_qr.then_some(url.as_bytes()));
            let click = |column, row| MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            };
            for (index, ch) in layout.label.chars().enumerate() {
                let x = 1 + index as u16 % layout.link.width;
                let y = 2 + index as u16 / layout.link.width;
                assert_eq!(term.backend().buffer()[(x, y)].symbol(), ch.to_string());
                assert!(matches!(
                    click_sign_in(app.current(), area, click(x, y)),
                    Some(Action::OpenAuthorization(link, id)) if link == url && id == "original"
                ));
            }
            assert!(click_sign_in(app.current(), area, click(0, 2)).is_none());
            assert!(click_sign_in(app.current(), area, click(1, 1)).is_none());
        }
        assert!(matches!(
            app.current_mut().key(press(KeyCode::Char('o'))),
            Some(Action::OpenAuthorization(link, id)) if link == url && id == "original"
        ));
        assert!(matches!(
            app.current_mut().key(press(KeyCode::Char('m'))),
            Some(Action::OpenAuthorization(link, id))
                if link == "https://id.example/manual" && id == "original"
        ));
        authorization_feedback(&mut app, false);
        assert!(app.failed);
        assert!(matches!(
            app.current_mut().key(press(KeyCode::Enter)),
            Some(Action::Resume(Tool::Nyxid, id)) if id == "original"
        ));
        Ok(())
    }

    // Reconstruct pixels from the final terminal cells, independently of the encoder
    // and layout. One cell contains two square modules, one above the other.
    fn decoded_qr(buf: &ratatui::buffer::Buffer) -> Option<Vec<u8>> {
        let white = Color::Rgb(255, 255, 255);
        let mut cells = buf.area.positions().filter(|&p| buf[p].bg == white);
        let first = cells.next()?;
        let last = cells.last().unwrap();
        let width = usize::from(last.x - first.x + 1);
        let height = 2 * usize::from(last.y - first.y + 1);
        let scale = 6;
        let mut pixels = vec![255; width * height * scale * scale];
        for y in 0..height {
            for x in 0..width {
                let cell = &buf[(first.x + x as u16, first.y + (y / 2) as u16)];
                assert_eq!(cell.bg, white);
                let dark = match cell.symbol() {
                    " " => false,
                    "█" => true,
                    "▀" => y % 2 == 0,
                    "▄" => y % 2 == 1,
                    other => panic!("unexpected QR glyph {other:?}"),
                };
                if dark {
                    assert_eq!(cell.fg, Color::Rgb(0, 0, 0));
                    assert!(x >= 4 && x + 4 < width && y >= 4 && y + 4 < height,
                        "lost quiet zone at {x},{y} of {width}x{height}");
                    for dy in 0..scale {
                        let offset = ((y * scale + dy) * width + x) * scale;
                        pixels[offset..offset + scale].fill(0);
                    }
                }
            }
        }
        let mut decoder = quircs::Quirc::default();
        let mut found = decoder.identify(width * scale, height * scale, &pixels);
        let data = found.next().expect("no QR detected").unwrap().decode().unwrap();
        assert!(found.next().is_none());
        Some(data.payload)
    }

    const LONG_URL: &str = "https://accounts.example.test/login/agent-key?user_code=ABCD-1234&key_source=new&key_name=nyx-llm&permissions=read%2Cwrite%2Cproxy";
    const MANUAL: &str = "https://accounts.example.test/login/agent-key";

    fn approval() -> nyx::Challenge {
        nyx::Challenge {
            url: LONG_URL.into(),
            manual_url: Some(MANUAL.into()),
            code: "ABCD-1234".into(),
            request_id: "original".into(),
        }
    }

    #[test]
    fn qr_decodes_issuer_links_in_both_login_views() -> Result<()> {
        let menu = authorization_page(Tool::Nyxid, approval());
        let Action::Qr(url, code) = &menu.items.last().unwrap().action else {
            panic!("missing Show QR code")
        };
        for page in [sign_in_page(approval())?, Page::qr(url, code.as_deref())?] {
            let app = App::with_root(page, false);
            for (w, h, expected) in [(80, 24, MANUAL), (100, 32, LONG_URL)] {
                let mut term = Terminal::new(TestBackend::new(w, h))?;
                term.draw(|frame| render(frame, &app))?;
                let buf = term.backend().buffer();
                assert_eq!(decoded_qr(buf).as_deref(), Some(expected.as_bytes()));
                let text: String = buf.content.iter().map(|c| c.symbol()).collect();
                assert!(text.contains("ABCD-1234"));
                if expected == MANUAL {
                    assert!(text.contains("enter code"));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn qr_full_url_pages_preserve_every_byte_and_allow_mouse_selection() -> Result<()> {
        let area = Rect::new(0, 0, 20, 6);
        let mut term = Terminal::new(TestBackend::new(area.width, area.height))?;
        for page in [sign_in_page(approval())?, Page::qr(LONG_URL, Some(&approval()))?] {
            let mut app = App::with_root(page, false);
            let interactive = app.current().sign_in.is_some();
            for expected in LONG_URL.as_bytes().chunks(80) {
                assert!(app.current_mut().key(press(KeyCode::Char('u'))).is_none());
                term.draw(|frame| render(frame, &app))?;
                assert!(!app.current().capture_sign_in_mouse(area));
                let cells = &term.backend().buffer().content;
                let text: String = cells[20..100].iter().map(|c| c.symbol()).collect();
                assert_eq!(text.trim_end().as_bytes(), expected);
            }
            app.current_mut().key(press(KeyCode::Char('u')));
            term.draw(|frame| render(frame, &app))?;
            assert_eq!(app.current().capture_sign_in_mouse(area), interactive);
            let text: String = term.backend().buffer().content.iter().map(|c| c.symbol()).collect();
            assert!(text.contains("Full URL") && text.contains("ABCD-1234"));
            if interactive {
                assert!(matches!(
                    app.current_mut().key(press(KeyCode::Enter)),
                    Some(Action::Resume(_, id)) if id == "original"
                ));
            } else {
                assert!(matches!(app.current_mut().key(press(KeyCode::Enter)), Some(Action::Back)));
            }
        }
        Ok(())
    }

    #[test]
    fn qr_without_a_short_alternative_never_rewrites_the_grant() -> Result<()> {
        let mut request = approval();
        request.manual_url = None;
        let mut app = App::with_root(sign_in_page(request)?, true);
        authorization_feedback(&mut app, false);
        for (w, h) in [(80, 24), (80, 25)] {
            let mut term = Terminal::new(TestBackend::new(w, h))?;
            term.draw(|frame| render(frame, &app))?;
            let buf = term.backend().buffer();
            let text: String = buf.content.iter().map(|c| c.symbol()).collect();
            assert!(text.contains("ABCD-1234") && text.contains("Full URL"));
            if h == 24 {
                assert!(decoded_qr(buf).is_none() && text.contains("Enlarge for QR"));
            } else {
                assert_eq!(decoded_qr(buf).as_deref(), Some(LONG_URL.as_bytes()));
            }
            assert!(matches!(
                app.current_mut().key(press(KeyCode::Char('o'))),
                Some(Action::OpenAuthorization(url, id)) if url == LONG_URL && id == "original"
            ));
        }
        Ok(())
    }

    #[test]
    fn start_offers_installation_or_reuses_the_displayed_model() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store(dir.path().to_owned());
        let mut clients = clients_page(&store);
        assert!(matches!(
            clients.key(press(KeyCode::Enter)),
            Some(Action::Client(Tool::Codex))
        ));
        clients.key(press(KeyCode::End));
        assert!(matches!(
            clients.key(press(KeyCode::Enter)),
            Some(Action::Client(Tool::Agy))
        ));
        let tool = Tool::Codex;
        let mut missing = client_page(&store, tool, false)?;
        assert!(matches!(
            missing.key(press(KeyCode::Enter)),
            Some(Action::Install(Tool::Codex, false))
        ));
        let nyx = Nyx::new(&store)?;
        store.select(
            tool,
            crate::state::Selection {
                id: "work".into(),
                name: "Work".into(),
                base: nyx.base.clone(),
                endpoint: format!("{}/proxy", nyx.base),
                pin_instance: true,
                model: "chosen".into(),
            },
        )?;
        let saved = nyx.settings(tool)?.current.unwrap();
        let mut page = client_page(&store, tool, true)?;
        assert!(page.intro.contains("chosen") && page.intro.contains("work"));
        assert!(matches!(
            page.key(press(KeyCode::Enter)),
            Some(Action::Saved(Tool::Codex, id)) if id == saved.snapshot_id
        ));
        page.key(press(KeyCode::Down));
        assert!(matches!(
            page.key(press(KeyCode::Enter)),
            Some(Action::Configure(Tool::Codex))
        ));
        Ok(())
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
        assert!(matches!(page.key(press(KeyCode::Enter)), Some(Action::Guided)));
        page.key(press(KeyCode::Up));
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
    fn file_browser_selects_compatible_files_and_opens_one_folder_at_a_time() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir(dir.path().join("configs"))?;
        std::fs::write(dir.path().join("My tools.toml"), "model='work'")?;
        std::fs::write(dir.path().join("saved.bak"), "old")?;
        std::fs::write(dir.path().join("configs/nested.toml"), "model='other'")?;
        let mut page = browse_page(Tool::Codex, dir.path(), false)?;
        let labels: Vec<_> = page.items.iter().map(|item| item.title.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Parent folder",
                "configs/",
                "My tools.toml",
                "Show all files"
            ]
        );
        assert!(
            matches!(page.key(press(KeyCode::Enter)), Some(Action::ImportFile(_, path)) if path.ends_with("My tools.toml"))
        );
        page.key(press(KeyCode::Home));
        assert!(
            matches!(page.key(press(KeyCode::Enter)), Some(Action::Browse(_, parent, false)) if dir.path().parent() == Some(parent.as_path()))
        );
        page.key(press(KeyCode::Down));
        assert!(
            matches!(page.key(press(KeyCode::Enter)), Some(Action::Browse(Tool::Codex, child, false)) if child == dir.path().join("configs"))
        );
        page.key(press(KeyCode::Down));
        assert!(
            matches!(page.key(press(KeyCode::Enter)), Some(Action::ImportFile(Tool::Codex, file)) if file == dir.path().join("My tools.toml"))
        );
        assert!(
            browse_page(Tool::Codex, dir.path(), true)?
                .items
                .iter()
                .any(|item| item.title == "saved.bak")
        );
        page.key(press(KeyCode::End));
        assert!(
            matches!(page.key(press(KeyCode::Enter)), Some(Action::Browse(_, path, true)) if path == dir.path())
        );
        Ok(())
    }

    #[test]
    fn confirmation_opens_with_cancel_and_requires_selecting_the_named_change() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store(dir.path().into());
        for action in [
            Action::Logout,
            Action::Install(Tool::Codex, true),
            Action::Auto(Tool::Claude, true),
            Action::SetBase("https://server.invalid".into()),
        ] {
            let mut page = confirmation(&store, &action)?.expect("risky action");
            assert_eq!(page.items[0].title, "Cancel");
            assert!(matches!(
                page.key(press(KeyCode::Enter)),
                Some(Action::Back)
            ));
            assert!(matches!(page.key(press(KeyCode::Esc)), Some(Action::Back)));
            page.key(press(KeyCode::Down));
            assert!(matches!(
                page.key(press(KeyCode::Enter)),
                Some(Action::Confirmed(_))
            ));
        }
        assert!(confirmation(&store, &Action::Launch(Tool::Codex, "current".into()))?.is_none());
        assert!(confirmation(&store, &Action::Install(Tool::Codex, false))?.is_none());
        Ok(())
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
        let mut details = profile_page(&store, Tool::Codex, "Work".into())?;
        details.key(press(KeyCode::End));
        assert!(matches!(details.key(press(KeyCode::Enter)),
            Some(Action::ApplyProfile(Tool::Codex, name)) if name == "Work"));
        let mut confirm = confirmation(&store, &Action::ApplyProfile(Tool::Codex, "Work".into()))?
            .expect("replace settings");
        assert!(matches!(
            confirm.key(press(KeyCode::Enter)),
            Some(Action::Back)
        ));
        assert!(confirm.intro.contains("backed up"));
        Ok(())
    }

    #[test]
    fn qr_encodes_the_url_alone_and_falls_back_to_text() -> Result<()> {
        let url = "https://id.example/device";
        let page = Page::qr(url, None)?;
        let app = App::with_root(page, false);
        for (w, h, enough_room) in [(80, 32, true), (44, 12, false)] {
            let mut term = Terminal::new(TestBackend::new(w, h))?;
            term.draw(|frame| render(frame, &app))?;
            let cells = &term.backend().buffer().content;
            assert_eq!(decoded_qr(term.backend().buffer()).as_deref(), enough_room.then_some(url.as_bytes()));
            let contents: String = cells.iter().map(|cell| cell.symbol()).collect();
            assert!(contents.contains(url) && contents.contains("Esc back"));
        }
        Ok(())
    }

    #[test]
    fn browser_result_keeps_the_original_request_and_focuses_the_next_step() {
        let request = nyx::Challenge {
            url: "https://id.example/sign-in".into(),
            manual_url: None,
            code: "ABC-123".into(),
            request_id: "1234".into(),
        };
        let mut app = App::with_root(authorization_page(Tool::Codex, request), false);
        authorization_feedback(&mut app, false);
        assert!(app.failed && app.feedback.contains("QR code"));
        assert!(
            matches!(app.current_mut().key(press(KeyCode::Enter)), Some(Action::OpenAuthorization(_, id)) if id == "1234")
        );
        authorization_feedback(&mut app, true);
        assert!(!app.failed);
        assert!(matches!(
            app.current_mut().key(press(KeyCode::Enter)),
            Some(Action::Resume(Tool::Codex, _))
        ));
    }

    #[test]
    fn small_terminal_scrolls_to_the_selected_configuration() -> Result<()> {
        let mut page = Page::new("Settings", "Choose a configuration.");
        for i in 0..35 {
            page.item(format!("Configuration {i}"), "", Action::Back);
        }
        page.key(press(KeyCode::End));
        let app = App::with_root(page, false);
        let mut term = Terminal::new(TestBackend::new(38, 10))?;
        term.draw(|frame| render(frame, &app))?;
        let cells: String = term
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(cells.contains("Configuration 34"));
        assert!(!cells.contains("Configuration 0"));
        Ok(())
    }

    #[test]
    fn device_page_keeps_the_address_and_code_visible_on_a_small_terminal() -> Result<()> {
        let page = authorization_page(
            Tool::Nyxid,
            nyx::Challenge {
                url: "https://id.example/device".into(),
                manual_url: None,
                code: "NX-1234".into(),
                request_id: "abcd".into(),
            },
        );
        let app = App::with_root(page, false);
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
