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
    about = "Manage private AI clients with NyxID. Run without arguments to open the terminal interface."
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
    /// Open the full-screen terminal interface
    Tui,
    /// Show PATH and managed installation paths and selected models
    Status,
    /// Install a private copy of a tool
    Install { tool: Tool },
    /// Download and activate a new private version of a tool
    Update { tool: Tool },
    /// Turn update checks before launch on or off
    AutoUpdate { tool: Tool, setting: Switch },
    /// Set the NyxID deployment URL
    Instance { url: String },
    /// Sign in by approving a device code in your browser
    Login {
        #[arg(long)]
        no_wait: bool,
    },
    /// Resume a pending device sign-in
    Resume,
    /// Sign out of this app's NyxID session
    Logout,
    /// Create a provider connection and print its authorization URL
    Connect {
        tool: Tool,
        #[arg(long, value_enum, default_value = "official")]
        upstream: Upstream,
    },
    /// List connections compatible with the client protocol
    Services {
        tool: Tool,
        /// Include other connections that can be used with an explicitly selected protocol
        #[arg(long)]
        all: bool,
    },
    /// List models available on a connection
    Models {
        tool: Tool,
        #[arg(long)]
        service: String,
    },
    /// Save the connection and model for a client
    Configure {
        tool: Tool,
        #[arg(long)]
        service: String,
        #[arg(long)]
        model: String,
    },
    /// List saved configurations available to restore
    History {
        tool: Tool,
        #[arg(long)]
        json: bool,
    },
    /// Restore a saved configuration
    Restore { tool: Tool, snapshot: String },
    /// Launch the vendor client and pass through the remaining arguments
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
                "The terminal interface requires an interactive terminal"
            );
            return ui::run(&store);
        }
        Action::Status => {
            for t in Tool::ALL {
                let s = store.settings(t)?;
                let installations = store.installations(t);
                println!(
                    "{}  {}  {}  Managed auto-update {}",
                    t.label(),
                    installations.status(),
                    s.current.map(|r| r.selection.model).unwrap_or_default(),
                    if s.auto_update { "on" } else { "off" }
                );
                for location in installations.locations() {
                    println!("  {location}");
                }
            }
        }
        Action::Install { tool } => {
            store.install(tool, false)?;
            println!("Installed {}", tool.label())
        }
        Action::Update { tool } => {
            store.install(tool, true)?;
            println!("Updated {}", tool.label())
        }
        Action::AutoUpdate { tool, setting } => store.auto(tool, matches!(setting, Switch::On))?,
        Action::Instance { url } => nyx::set_base(&store, &url)?,
        Action::Login { no_wait } => {
            let nyx = Nyx::new(&store)?;
            let challenge = nyx.login()?;
            println!(
                "Sign-in URL: {}\nDevice code: {}",
                challenge.url, challenge.code
            );
            io::stdout().flush()?;
            if !no_wait {
                nyx.resume()?;
                println!("Signed in")
            }
        }
        Action::Resume => {
            Nyx::new(&store)?.resume()?;
            println!("Signed in")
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
            println!("Selected {} / {}", s.name, model)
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
            println!("Configuration restored")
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
