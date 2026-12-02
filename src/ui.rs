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
            .context("无法将此网址生成二维码，请使用原网址")?
            .render::<Dense1x2>()
            .build();
        let mut intro = format!("网址  {}", visible(address));
        if let Some(code) = device_code {
            intro.push_str(&format!("\n设备码    {}", visible(code)));
        }
        let mut page = Self::new("手机扫码", intro);
        page.qr = Some(image);
        page.item("返回", "返回网页授权操作。", Action::Back);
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
        "工具列表",
        "首次使用请先选择要使用的工具，按回车查看安装和配置步骤。",
    );
    for tool in Tool::ALL {
        let installations = store.installations(tool);
        let help = match tool {
            Tool::Nyxid => "管理 NyxID 设备登录、账户和部署地址。",
            Tool::Codex => "安装 OpenAI Codex，使用 NyxID 连接选择模型后启动。",
            Tool::Claude => "安装 Claude Code，选择支持 Anthropic 协议的模型后启动。",
            Tool::Agy => "安装 Google Antigravity，选择支持 Google 协议的模型后启动。",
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
        format!("当前部署  {}", visible(Nyx::new(store)?.base.as_str()))
    } else if let Some(selection) = model {
        format!(
            "当前模型  {}  ·  {}",
            visible(&selection.name),
            visible(&selection.model)
        )
    } else {
        "首次配置时需要 NyxID 账户，在网页授权后即可选择连接和模型。".into()
    };
    for location in installations.locations() {
        intro.push('\n');
        intro.push_str(&location);
    }
    let mut page = Page::new(tool.label(), intro);
    if !installed {
        page.item(
            format!("安装 {} 的应用内副本", tool.label()),
            format!(
                "从官方渠道安装到 {}，供本应用登录或启动。",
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
            "设备登录",
            "取得授权网址和设备码，可在另一台设备上完成批准。",
            Action::Login(tool),
        );
        page.item(
            "继续已有授权",
            "批准后继续先前的设备登录请求。",
            Action::Resume(tool),
        );
        page.item("查看登录状态", "验证当前部署的账户授权。", Action::Verify);
        page.item(
            "修改部署地址",
            "填写自托管 NyxID 地址，账户按部署隔离保存。",
            Action::Deployment,
        );
        page.item(
            "退出当前账户",
            "结束本应用在当前部署的登录。",
            Action::Logout,
        );
    } else {
        if installed && model.is_some() {
            page.item(
                format!("启动 {}", tool.label()),
                "使用当前模型启动客户端。退出客户端后会返回这里。",
                Action::Launch(tool),
            );
        }
        page.item(
            "配置连接和模型",
            "读取兼容的连接。首次使用时可登录 NyxID，并从网页添加供应商。",
            Action::Configure(tool),
        );
        page.item(
            "设备登录",
            "用浏览器批准账户授权，之后可选择连接。",
            Action::Login(tool),
        );
        page.item(
            "恢复历史模型",
            "选择之前使用过的连接和模型。",
            Action::History(tool),
        );
    }
    if installed {
        page.item(
            format!("更新 {}", tool.label()),
            "下载并验证官方版本后切换到新版本。",
            Action::Install(tool, true),
        );
    }
    let state = if settings.auto_update {
        "开启"
    } else {
        "关闭"
    };
    page.item(
        format!("应用内自动更新  ·  {state}"),
        "切换自动更新。开启后，使用工具时会按更新周期检查。",
        Action::Auto(tool, !settings.auto_update),
    );
    Ok(page)
}

fn services_page(store: &Store, tool: Tool, all: bool) -> Result<Page> {
    let nyx = Nyx::new(store)?;
    if let Err(error) = nyx.token() {
        let mut page = Page::new(
            "登录 NyxID",
            format!("{}。登录后可继续选择连接。", visible(error.to_string())),
        );
        page.item(
            "设备登录",
            "在浏览器中输入设备码，授权本应用访问 NyxID。",
            Action::Login(tool),
        );
        page.item(
            "继续已有授权",
            "如果已经在网页批准，直接继续上次的请求。",
            Action::Resume(tool),
        );
        return Ok(page);
    }
    let services = nyx.services(tool, all)?;
    let intro = if services.is_empty() {
        "列表中没有连接。已有多协议网关可查看其他连接。新用户可添加供应商连接，并在设备登录时授权访问。"
    } else {
        "按连接名称和实例 ID 选择。选择后可以查看模型或输入模型 ID。"
    };
    let mut page = Page::new(format!("{} · 选择连接", tool.label()), intro);
    for service in services {
        let title = format!("{}  ·  {}", visible(&service.name), visible(&service.id));
        page.item(
            title,
            format!("连接地址  {}", visible(&service.endpoint)),
            Action::Models(tool, Rc::new(service)),
        );
    }
    if !all {
        page.item(
            "按当前客户端协议使用其他连接",
            "用于支持多种协议的网关。请确认上游支持本客户端的请求格式。",
            Action::OtherConnections(tool),
        );
    }
    page.item(
        "添加供应商连接",
        "在 NyxID 的连接页面授权供应商。",
        Action::Providers(tool),
    );
    Ok(page)
}

fn models_page(store: &Store, tool: Tool, service: Rc<Service>) -> Result<Page> {
    let nyx = Nyx::new(store)?;
    let (models, intro) = match nyx.models(&service) {
        Ok(models) if models.is_empty() => (
            models,
            "此连接未公布模型列表。请填写供应商提供的模型 ID。".into(),
        ),
        Ok(models) => (
            models,
            format!(
                "连接  {}  ·  {}",
                visible(&service.name),
                visible(&service.id)
            ),
        ),
        Err(error) => (
            Vec::new(),
            format!(
                "读取模型列表失败：{}。可返回重试，或输入已知的模型 ID。",
                visible(format!("{error:#}"))
            ),
        ),
    };
    let mut page = Page::new("选择模型", intro);
    for model in models {
        page.item(
            visible(&model),
            "将此模型应用到当前客户端。",
            Action::Select(tool, service.clone(), model),
        );
    }
    page.item(
        "手动输入模型 ID",
        "填写供应商支持的完整模型标识。",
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
    text.lines()
        .map(|s| Line::raw(s).width().div_ceil(width).max(1))
        .sum::<usize>()
        .min(u16::MAX as usize) as u16
}

fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    if area.width < 20 || area.height < 6 {
        frame.render_widget(
            Paragraph::new("请放大窗口。Esc 返回，q 退出。").wrap(Wrap { trim: false }),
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
                Paragraph::new("窗口较小，请直接访问上方网址，或放大窗口扫码。")
                    .wrap(Wrap { trim: false }),
                middle,
            );
        }
    } else if let Some((_, value)) = &page.input {
        let input = Paragraph::new(format!("{value}▏"))
            .wrap(Wrap { trim: false })
            .block(box_block("输入"));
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
            .block(box_block("操作"))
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
                    .block(box_block("说明"))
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
        "Enter / Esc 返回     q 退出"
    } else if page.input.is_some() {
        "Enter 保存  Esc 返回  Ctrl-U 清空"
    } else if body.width < 45 {
        "↑↓ 选择  Enter 确认  Esc 返回"
    } else {
        "↑ ↓ 选择     Enter 确认     Esc 返回     q 退出"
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
        "填写供应商凭据",
        format!(
            "连接网址  {}\n请在网页保存，然后返回这里读取连接。",
            visible(url)
        ),
    );
    page.item(
        "已填写，读取连接",
        "从 NyxID 读取账户当前可用的连接。",
        Action::Configure(tool),
    );
    page.item(
        "重新打开网页",
        "打开同一个填写页面。",
        Action::OpenForm(tool, url.into()),
    );
    page.item(
        "显示二维码",
        "使用手机扫码填写。",
        Action::Qr(url.into(), None),
    );
    page
}

fn form_feedback(app: &mut App, opened: bool) {
    if opened {
        app.message("已请求打开浏览器。", false);
    } else {
        app.message("无法打开浏览器，可复制上方网址或选择「显示二维码」。", true);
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
        .context("无法打开浏览器，请用浏览器访问上方网址")?;
    ensure!(result.success(), "浏览器未打开，请用浏览器访问上方网址");
    Ok(())
}

fn busy(action: &Action) -> Option<&'static str> {
    match action {
        Action::Install(..) => Some("正在安装官方工具，安装器将接管终端…"),
        Action::Login(_) => Some("正在获取设备授权请求…"),
        Action::Resume(_) => Some("正在继续设备授权，请先在网页完成批准…"),
        Action::Configure(_) => Some("正在读取账户和兼容的连接…"),
        Action::Connect(..) => Some("正在准备官方连接页面…"),
        Action::Models(..) => Some("正在读取此连接的模型…"),
        Action::Verify | Action::Logout => Some("正在读取账户状态…"),
        Action::Browse(..) => Some("正在打开浏览器…"),
        Action::Launch(_) => Some("正在移交终端…"),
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
            app.message(format!("{} 已就绪。", tool.label()), false);
        }
        Action::Login(tool) => {
            let challenge = screen.handoff(|| {
                println!("正在准备 NyxID 并获取设备码…");
                Nyx::new(store)?.login()
            })?;
            let mut page = Page::new(
                "NyxID 设备授权",
                format!(
                    "授权网址  {}\n设备码    {}\n在网页输入设备码，选中要使用的连接并批准，然后选择「继续登录」。",
                    visible(&challenge.url),
                    visible(&challenge.code)
                ),
            );
            page.item(
                "打开授权网页",
                "也可以在其他设备的浏览器访问上方网址。",
                Action::Browse(challenge.url.clone(), Some(challenge.code.clone())),
            );
            page.item(
                "继续登录",
                "读取此请求的授权结果。离开本页后也可从 NyxID 工具页继续。",
                Action::Resume(tool),
            );
            page.item(
                "显示二维码",
                "使用手机扫码打开网页，再输入屏幕上的设备码。",
                Action::Qr(challenge.url, Some(challenge.code)),
            );
            app.pages.push(page);
        }
        Action::Browse(url, code) => match open_browser(&url) {
            Ok(()) => app.message("请在网页完成授权，完成后返回此窗口。", false),
            Err(_) => {
                app.pages.push(Page::qr(&url, code.as_deref())?);
                app.message(
                    "当前环境无法打开桌面浏览器。可用手机扫码，或直接访问上方网址。",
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
            app.message("设备登录已完成。", false);
        }
        Action::Verify => {
            Nyx::new(store)?.token()?;
            app.message("已取得当前部署的登录凭据。", false);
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
                "添加供应商连接",
                "选择上游后，浏览器会打开 NyxID 安全填写页。",
            );
            for upstream in [Upstream::Aelf, Upstream::Official] {
                page.item(
                    upstream.label(),
                    format!("为 {} 添加连接。", tool.label()),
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
            "手动输入模型 ID",
            "填写供应商公布的完整 ID，按回车应用。",
            Field::Model(tool, service),
            String::new(),
        )),
        Action::Select(tool, service, model) => {
            ensure!(!model.is_empty(), "请输入模型 ID");
            let value = Nyx::new(store)?.selection(&service, &model)?;
            store.select(tool, value)?;
            app.reset_tool(store, tool)?;
            app.message(format!("已应用模型 {}。", visible(model)), false);
        }
        Action::History(tool) => {
            let history = store.settings(tool)?.history;
            let mut page = Page::new("恢复历史模型", "选择一次历史配置，将它恢复为当前配置。");
            for revision in history {
                let old = revision.selection;
                page.item(
                    format!("{}  ·  {}", visible(old.name), visible(old.model)),
                    format!(
                        "连接实例  {}\n快照  {}",
                        visible(old.id),
                        visible(&revision.snapshot_id)
                    ),
                    Action::Restore(tool, revision.snapshot_id),
                );
            }
            if page.items.is_empty() {
                page.intro = "暂无可恢复的模型。切换模型后，可在这里恢复此前的选择。".into();
                page.item("返回工具页", "查看当前工具的配置。", Action::Back);
            }
            app.pages.push(page);
        }
        Action::Restore(tool, id) => {
            store.restore(tool, &id)?;
            app.reset_tool(store, tool)?;
            app.message("已恢复所选模型。", false);
        }
        Action::Launch(tool) => {
            let status = screen.handoff(|| launch::run(store, tool, &[]))?;
            app.reset_tool(store, tool)?;
            app.message(
                format!("{} 已退出，退出码 {status}。", tool.label()),
                status != 0,
            );
        }
        Action::Auto(tool, on) => {
            store.auto(tool, on)?;
            app.reset_tool(store, tool)?;
            app.message(
                if on {
                    "已开启自动更新。"
                } else {
                    "已关闭自动更新。"
                },
                false,
            );
        }
        Action::Deployment => {
            let base = Nyx::new(store)?.base;
            app.pages.push(Page::form(
                "修改部署地址",
                "输入完整的 NyxID 部署地址。按 Ctrl-U 可清空原地址。",
                Field::Base,
                base.to_string(),
            ));
        }
        Action::SetBase(value) => {
            nyx::set_base(store, &value)?;
            app.reset_tool(store, Tool::Nyxid)?;
            app.message("部署地址已保存。", false);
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
        let mut page = Page::form("部署", "", Field::Base, "旧".into());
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
            "NyxID 设备授权",
            "授权网址  https://id.example/device\n设备码    NX-1234\n在浏览器中批准后返回。",
        );
        page.item(
            "打开授权网页",
            "使用浏览器访问上方网址。",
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
