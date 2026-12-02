mod launch;
mod nyx;
mod state;
mod tools;
mod ui;

use anyhow::{Result, ensure};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use nyx::{Nyx, Upstream};
use state::{Store, Tool};
use std::io::{self, IsTerminal, Write};

#[derive(Parser)]
#[command(
    name = "nyx-llm",
    version,
    about = "用 NyxID 管理私有 AI 客户端。直接打开进入中文终端界面。"
)]
struct App {
    #[command(subcommand)]
    command: Option<Action>,
}
#[derive(Clone, Copy, ValueEnum)]
enum Switch {
    On,
    Off,
}
#[derive(Subcommand)]
enum Action {
    /// 打开中文全屏界面
    Tui,
    /// 显示 PATH、应用内的安装路径与当前模型
    Status,
    /// 安装应用专用副本
    Install { tool: Tool },
    /// 下载并切换到新的私有版本
    Update { tool: Tool },
    /// 启动前自动检查更新
    AutoUpdate { tool: Tool, setting: Switch },
    /// 选择 NyxID 部署地址
    Instance { url: String },
    /// 在浏览器批准设备登录
    Login {
        #[arg(long)]
        no_wait: bool,
    },
    /// 继续之前的设备授权
    Resume,
    /// 注销本应用 NyxID 会话
    Logout,
    /// 创建供应商连接，打印浏览器授权地址
    Connect {
        tool: Tool,
        #[arg(long, value_enum, default_value = "official")]
        upstream: Upstream,
    },
    /// 列出协议匹配的连接
    Services {
        tool: Tool,
        /// 包括由用户显式选择协议的其他连接
        #[arg(long)]
        all: bool,
    },
    /// 查看指定连接提供的模型
    Models {
        tool: Tool,
        #[arg(long)]
        service: String,
    },
    /// 保存专用配置
    Configure {
        tool: Tool,
        #[arg(long)]
        service: String,
        #[arg(long)]
        model: String,
    },
    /// 列出可以恢复的配置
    History {
        tool: Tool,
        #[arg(long)]
        json: bool,
    },
    /// 恢复历史配置
    Restore { tool: Tool, snapshot: String },
    /// 启动厂商客户端，转交其余参数
    Run {
        tool: Tool,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        arguments: Vec<String>,
    },
}

fn execute(action: Option<Action>) -> Result<i32> {
    if action.is_none() && !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        App::command().print_help()?;
        println!();
        return Ok(0);
    }
    let store = Store::open()?;
    match action.unwrap_or(Action::Tui) {
        Action::Tui => {
            ensure!(
                io::stdin().is_terminal() && io::stdout().is_terminal(),
                "TUI 需要交互终端"
            );
            return ui::run(&store);
        }
        Action::Status => {
            for t in Tool::ALL {
                let s = store.settings(t)?;
                let installations = store.installations(t);
                println!(
                    "{}  {}  {}  应用内自动更新{}",
                    t.label(),
                    installations.status(),
                    s.current.map(|r| r.selection.model).unwrap_or_default(),
                    if s.auto_update { "开" } else { "关" }
                );
                for location in installations.locations() {
                    println!("  {location}");
                }
            }
        }
        Action::Install { tool } => {
            store.install(tool, false)?;
            println!("{} 已安装", tool.label())
        }
        Action::Update { tool } => {
            store.install(tool, true)?;
            println!("{} 已更新", tool.label())
        }
        Action::AutoUpdate { tool, setting } => store.auto(tool, matches!(setting, Switch::On))?,
        Action::Instance { url } => nyx::set_base(&store, &url)?,
        Action::Login { no_wait } => {
            let nyx = Nyx::new(&store)?;
            let challenge = nyx.login()?;
            println!("登录地址  {}\n设备码    {}", challenge.url, challenge.code);
            io::stdout().flush()?;
            if !no_wait {
                nyx.resume()?;
                println!("已登录")
            }
        }
        Action::Resume => {
            Nyx::new(&store)?.resume()?;
            println!("已登录")
        }
        Action::Logout => {
            println!("{}", Nyx::new(&store)?.logout()?);
        }
        Action::Connect { tool, upstream } => {
            println!("{}", Nyx::new(&store)?.connect(tool, upstream)?)
        }
        Action::Services { tool, all } => {
            let n = Nyx::new(&store)?;
            for s in n.services(tool, all)? {
                println!("{}\t{}\t{}", s.id, s.name, s.endpoint)
            }
        }
        Action::Models { tool, service } => {
            let n = Nyx::new(&store)?;
            let s = n.service(tool, &service)?;
            for m in n.models(&s)? {
                println!("{m}")
            }
        }
        Action::Configure {
            tool,
            service,
            model,
        } => {
            let n = Nyx::new(&store)?;
            let s = n.service(tool, &service)?;
            store.select(tool, n.selection(&s, &model)?)?;
            println!("已选用 {} / {}", s.name, model)
        }
        Action::History { tool, json } => {
            let entries = store.settings(tool)?.history;
            if json {
                println!("{}", serde_json::to_string(&entries)?)
            } else {
                for e in entries {
                    println!("{}\t{}\t{}", e.snapshot_id, e.created_at, e.selection.model)
                }
            }
        }
        Action::Restore { tool, snapshot } => {
            store.restore(tool, &snapshot)?;
            println!("配置已恢复")
        }
        Action::Run { tool, arguments } => return launch::run(&store, tool, &arguments),
    }
    Ok(0)
}
fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("__nyx-relay")) {
        if let Err(e) = launch::serve_relay() {
            eprintln!("nyx-llm: {e:#}");
            std::process::exit(1)
        }
        return;
    }
    let code = match execute(App::parse().command) {
        Ok(status) => status,
        Err(e) => {
            eprintln!("nyx-llm: {e:#}");
            1
        }
    };
    std::process::exit(code)
}
