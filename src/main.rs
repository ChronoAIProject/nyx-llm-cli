mod launch;
mod nyx;
mod platform;
mod profiles;
mod project;
mod state;
mod tools;
mod ui;

use anyhow::{Context, Result, ensure};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use nyx::{Nyx, Upstream};
use state::{Store, Tool};
use std::io::{self, IsTerminal, Write};

#[derive(Parser)]
#[command(
    name = "nyx-llm",
    version,
    about = "Manage CLI installations, configuration profiles and NyxID connections. Run without arguments to open the terminal interface."
)]
struct App {
    /// Confirm a change to the account, shared tool, or saved settings
    #[arg(long, short, help = "Confirm changes without prompting")]
    yes: bool,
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
    /// Automatically sign in and launch a compatible client in this directory
    Start,
    /// Use the saved model in a project. Pass client options after --
    Open {
        tool: Tool,
        /// Existing directory, or a new directory for --clone
        directory: std::path::PathBuf,
        /// Clone an HTTPS or SSH repository before launching
        #[arg(long = "clone", value_name = "URL")]
        repository: Option<String>,
        #[arg(last = true)]
        arguments: Vec<String>,
    },
    /// Open the full-screen terminal interface
    Tui,
    /// Show detected CLI locations and selected models
    Status,
    /// Install a missing CLI for the current user
    Install { tool: Tool },
    /// Update nyx-llm (native installer) or a CLI it installed for this user
    Update {
        tool: Option<Tool>,
        #[arg(long = "yes", short = 'y', help = "Confirm the change without prompting")]
        confirmed: bool,
    },
    /// Turn update checks before launch on or off
    AutoUpdate {
        tool: Tool,
        setting: Switch,
        #[arg(long = "yes", short = 'y', help = "Confirm the change without prompting")]
        confirmed: bool,
    },
    /// Set the NyxID deployment URL
    Instance {
        url: String,
        #[arg(long = "yes", short = 'y', help = "Confirm the change without prompting")]
        confirmed: bool,
    },
    /// Sign in by approving a device code in your browser
    Login {
        #[arg(long)]
        no_wait: bool,
    },
    /// Resume a pending device sign-in
    Resume,
    /// Sign out of this app's NyxID session
    Logout {
        #[arg(long = "yes", short = 'y', help = "Confirm the change without prompting")]
        confirmed: bool,
    },
    /// Create a provider connection and print its authorization URL
    Connect {
        tool: Tool,
        #[arg(long, value_enum, default_value = "official")]
        upstream: Upstream,
    },
    /// List recommended connections for the client protocol
    Services {
        tool: Tool,
        /// Include other connections. Compatibility is not guaranteed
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
        #[arg(long = "yes", short = 'y', help = "Confirm the change without prompting")]
        confirmed: bool,
        tool: Tool,
        #[arg(long)]
        service: String,
        #[arg(long)]
        model: String,
    },
    /// Back up, switch or temporarily run native client settings
    Profile {
        #[arg(long = "yes", short = 'y', help = "Confirm the change without prompting")]
        confirmed: bool,
        #[command(subcommand)]
        command: Profile,
    },
    /// List saved NyxID model selections available to restore
    History {
        tool: Tool,
        #[arg(long)]
        json: bool,
    },
    /// Restore a saved NyxID connection and model
    Restore {
        tool: Tool,
        snapshot: String,
        #[arg(long = "yes", short = 'y', help = "Confirm the change without prompting")]
        confirmed: bool,
    },
    /// Launch the vendor client and pass through the remaining arguments
    Run {
        tool: Tool,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        arguments: Vec<String>,
    },
}

#[derive(Subcommand)]
enum Profile {
    /// Save the current user configuration under a new name
    Backup { tool: Tool, name: Option<String> },
    /// Save a configuration from a TOML (Codex) or JSON (Claude/agy) file
    Import {
        tool: Tool,
        /// File to import, or a custom profile name when followed by FILE
        name_or_file: std::path::PathBuf,
        file: Option<std::path::PathBuf>,
    },
    /// List saved profiles and automatic backups
    List { tool: Tool },
    /// Back up current settings and apply a saved profile globally
    #[command(visible_alias = "restore")]
    Apply {
        tool: Tool,
        name: String,
        #[arg(long = "yes", short = 'y', help = "Confirm the change without prompting")]
        confirmed: bool,
    },
    /// Launch the installed CLI with this profile for one session
    Run {
        tool: Tool,
        name: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        arguments: Vec<String>,
    },
}

fn confirm(yes: bool, question: &str) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    ensure!(
        io::stdin().is_terminal() && io::stderr().is_terminal(),
        "{question} Pass --yes to confirm in a script."
    );
    eprint!("{question} [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    let accepted = matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes");
    if !accepted {
        eprintln!("Cancelled.");
    }
    Ok(accepted)
}

fn show_sign_in(mut out: impl Write, challenge: &nyx::Challenge, open: bool) -> Result<()> {
    writeln!(out, "Sign-in URL: {}\nDevice code: {}", challenge.url, challenge.code)?;
    if let Some(manual) = &challenge.manual_url {
        writeln!(out, "If the link fails, enter the code at {manual}")?;
    }
    out.flush()?;
    if open {
        let _ = ui::open_browser(&challenge.url);
    }
    Ok(())
}

fn wait_for_sign_in(
    id: &str,
    mut resume: impl FnMut(&str) -> Result<()>,
    renew: impl FnOnce(&str) -> Result<String>,
    mut pause: impl FnMut(&anyhow::Error),
) -> Result<()> {
    let mut wait = |id: &str| loop {
        match resume(id) {
            Err(error) if error.is::<nyx::SignInPending>() => pause(&error),
            outcome => break outcome,
        }
    };
    match wait(id) {
        Err(error) if error.is::<nyx::SignInExpired>() => wait(&renew(id)?),
        outcome => outcome,
    }
}

fn resume_interactive(nyx: &Nyx, id: &str, mut out: impl Write) -> Result<()> {
    wait_for_sign_in(
        id,
        |id| nyx.resume(Some(id)),
        |expired| {
            let next = nyx.renew(expired)?;
            writeln!(out, "The previous device code expired. Use this new code.")?;
            show_sign_in(&mut out, &next, true)?;
            Ok(next.request_id)
        },
        |error| {
            eprintln!("{error}. Retrying the same request...");
            // NyxID enforces any longer server-specified delay on the next resume.
            std::thread::sleep(std::time::Duration::from_secs(5));
        },
    )
}

#[test]
fn interactive_sign_in_renews_only_once_and_only_on_expiry() {
    for expires_again in [false, true] {
        let mut checked = Vec::new();
        let result = wait_for_sign_in(
            "original",
            |id| {
                checked.push(id.to_owned());
                if id == "original" || expires_again {
                    return Err(nyx::SignInExpired.into());
                }
                Ok(())
            },
            |id| {
                assert_eq!(id, "original");
                Ok("replacement".into())
            },
            |_| panic!("expired requests cannot be retried"),
        );
        assert_eq!(checked, ["original", "replacement"]);
        if expires_again {
            assert!(result.unwrap_err().is::<nyx::SignInExpired>());
        } else {
            result.unwrap();
        }
    }
    let denied = wait_for_sign_in(
        "original",
        |_| anyhow::bail!("denied"),
        |_| panic!("denial must not create a new request"),
        |_| panic!("denial must not retry the same request"),
    );
    assert_eq!(denied.unwrap_err().to_string(), "denied");
}

fn with_sign_in<T>(nyx: &Nyx, operation: impl Fn() -> Result<T>) -> Result<T> {
    match operation() {
        Err(error) if nyx::needs_sign_in(&error) => {
            if !(io::stdin().is_terminal() && io::stderr().is_terminal()) {
                return Err(error.context("NyxID login required. Run `nyx-llm login` in a terminal"));
            }
            let challenge = nyx.login()?;
            show_sign_in(io::stderr(), &challenge, true)?;
            resume_interactive(nyx, &challenge.request_id, io::stderr())?;
            operation()
        }
        outcome => outcome,
    }
}

fn launch_client(
    store: &Store,
    tool: Tool,
    arguments: &[String],
    project: Option<&project::Project>,
) -> Result<i32> {
    let nyx = Nyx::new(store)?;
    let current = nyx.settings(tool)?.current;
    let snapshot = current.as_ref().map(|r| r.snapshot_id.as_str());
    with_sign_in(&nyx, || launch::run(store, tool, arguments, snapshot, project))
}

fn profile(store: &Store, command: Profile, yes: bool) -> Result<i32> {
    match command {
        Profile::Backup { tool, name } => {
            let name = if let Some(name) = name {
                store.backup_profile(tool, &name)?;
                name
            } else {
                store
                    .snapshot_current(tool)?
                    .context("There is no settings file to back up yet")?
            };
            println!("Saved profile {name}");
        }
        Profile::Import {
            tool,
            name_or_file,
            file,
        } => {
            let name = if let Some(file) = file {
                let name = name_or_file.to_str().context("Use a UTF-8 profile name")?;
                store.import_profile(tool, name, &file)?;
                name.to_owned()
            } else {
                store.import_from_path(tool, &name_or_file)?
            };
            println!("Imported profile {name}");
        }
        Profile::List { tool } => {
            if let Err(error) = store.snapshot_current(tool) {
                eprintln!("Could not back up current settings: {error:#}");
            }
            for name in store.profiles(tool)? {
                println!("{name}");
            }
        }
        Profile::Apply {
            tool,
            name,
            confirmed,
        } => {
            if !confirm(
                yes || confirmed,
                &format!(
                    "Back up and replace the global {} settings with '{}'?",
                    tool.label(),
                    name.escape_debug()
                ),
            )? {
                return Ok(0);
            }
            let backup = store.apply_profile(tool, &name)?;
            println!("Applied {name}. Previous configuration: {backup}");
        }
        Profile::Run {
            tool,
            name,
            arguments,
        } => {
            return launch::run_profile(store, tool, &name, &arguments);
        }
    }
    Ok(0)
}

fn execute(app: App) -> Result<i32> {
    let App {
        command: action,
        yes,
    } = app;
    if action.is_none() && !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        App::command().print_help()?;
        println!();
        return Ok(0);
    }
    let store = Store::open()?;
    match action.unwrap_or(Action::Start) {
        Action::Profile { command, confirmed } => {
            return profile(&store, command, yes || confirmed);
        }
        mode @ (Action::Tui | Action::Start) => {
            ensure!(
                io::stdin().is_terminal() && io::stdout().is_terminal(),
                "The terminal interface requires an interactive terminal"
            );
            return match mode {
                Action::Start => ui::start(&store),
                _ => ui::run(&store),
            };
        }
        Action::Status => {
            let nyx = Nyx::new(&store)?;
            for t in Tool::ALL {
                let s = nyx.settings(t)?;
                let installations = store.installations(t);
                println!("{}  {}", t.label(), installations.status());
                if t == Tool::Nyxid {
                    println!("  Deployment: {}", nyx.base);
                }
                if let Some(current) = s.current {
                    println!("  Connection: {} ({})", current.selection.name, current.selection.id);
                    println!("  Model: {}", current.selection.model);
                }
                if installations.can_update() {
                    println!(
                        "  Auto-update: {}",
                        if s.auto_update { "on" } else { "off" }
                    );
                } else if installations.available() {
                    println!("  Updates: original installer or package manager");
                }
                for location in installations.locations() {
                    println!("  {location}");
                }
            }
        }
        Action::Install { tool } => {
            store.install(tool, false)?;
            println!(
                "Using {} at {}",
                tool.label(),
                store.binary(tool)?.display()
            )
        }
        Action::Update { tool: None, .. } => anyhow::bail!(
            "Use the native install script to update nyx-llm, or rebuild your Docker installation"
        ),
        Action::Update {
            tool: Some(tool),
            confirmed,
        } => {
            let installation = store.installations(tool);
            if installation.can_update()
                && !confirm(
                    yes || confirmed,
                    &format!(
                        "Update the shared {} executable for your account?",
                        tool.label()
                    ),
                )?
            {
                return Ok(0);
            }
            store.install(tool, true)?;
            println!("Updated {}", tool.label())
        }
        Action::AutoUpdate {
            tool,
            setting,
            confirmed,
        } => {
            if matches!(setting, Switch::On) {
                ensure!(
                    store.installations(tool).can_update(),
                    "Auto-update is available for tools installed by nyx-llm for this user"
                );
                if !store.settings(tool)?.auto_update
                    && !confirm(
                        yes || confirmed,
                        &format!(
                            "Allow automatic updates to the shared {} executable?",
                            tool.label()
                        ),
                    )?
                {
                    return Ok(0);
                }
            }
            store.auto(tool, matches!(setting, Switch::On))?;
        }
        Action::Instance { url, confirmed } => {
            if !confirm(
                yes || confirmed,
                &format!(
                    "Use {} for NyxID sign-in and connections?",
                    url.escape_debug()
                ),
            )? {
                return Ok(0);
            }
            nyx::set_base(&store, &url)?;
        }
        Action::Login { no_wait } => {
            let nyx = Nyx::new(&store)?;
            let challenge = nyx.login()?;
            let interactive = !no_wait && io::stdin().is_terminal() && io::stdout().is_terminal();
            show_sign_in(io::stdout(), &challenge, interactive)?;
            if !no_wait {
                if interactive {
                    resume_interactive(&nyx, &challenge.request_id, io::stdout())?;
                } else {
                    nyx.resume(Some(&challenge.request_id))?;
                }
                println!("Signed in")
            }
        }
        Action::Resume => {
            let nyx = Nyx::new(&store)?;
            if io::stdin().is_terminal() && io::stdout().is_terminal() {
                let pending = nyx.pending_challenge()?
                    .context("No device sign-in is pending. Start a new sign-in")?;
                resume_interactive(&nyx, &pending.request_id, io::stdout())?;
            } else {
                nyx.resume(None)?;
            }
            println!("Signed in")
        }
        Action::Logout { confirmed } => {
            if !confirm(
                yes || confirmed,
                "Sign out of NyxID and revoke this app's session?",
            )? {
                return Ok(0);
            }
            println!("{}", Nyx::new(&store)?.logout()?);
        }
        Action::Connect { tool, upstream } => {
            let nyx = Nyx::new(&store)?;
            println!("{}", with_sign_in(&nyx, || nyx.connect(tool, upstream))?)
        }
        Action::Services { tool, all } => {
            let nyx = Nyx::new(&store)?;
            let services = with_sign_in(&nyx, || nyx.services(tool, all))?;
            let client = tool.name();
            if services.is_empty() {
                if all {
                    eprintln!("No connections found. Add a provider with nyx-llm connect {client}");
                } else {
                    eprintln!(
                        "No recommended connections for {}. Try nyx-llm services {client} --all or add a provider with nyx-llm connect {client}",
                        tool.label()
                    );
                }
            } else if all {
                eprintln!(
                    "This list can include non-model services. Compatibility with {} is not guaranteed.",
                    tool.label()
                );
            }
            for s in services {
                println!("{}\t{}\t{}", s.id, s.name, s.endpoint)
            }
        }
        Action::Models { tool, service } => {
            let n = Nyx::new(&store)?;
            let (s, models) = with_sign_in(&n, || {
                let mut s = n.service(tool, &service)?;
                let models = n.models(&mut s)?;
                Ok((s, models))
            })?;
            if s.id == nyx::PLATFORM_ID {
                eprintln!("{}", s.name);
                if models.is_empty() {
                    eprintln!("No eligible platform models. Check account access or choose another connection with nyx-llm services agy");
                }
            } else if models.is_empty() {
                eprintln!(
                    "No models listed. Replace MODEL_ID with an ID from your provider.\nnyx-llm configure {} --service '{}' --model MODEL_ID",
                    tool.name(),
                    s.id.replace('\'', "'\\''")
                );
            }
            for m in models {
                println!("{m}")
            }
        }
        Action::Configure {
            confirmed,
            tool,
            service,
            model,
        } => {
            let n = Nyx::new(&store)?;
            let (s, selection) = with_sign_in(&n, || {
                let s = n.service(tool, &service)?;
                let selection = n.selection(&s, &model)?;
                Ok((s, selection))
            })?;
            if n
                .settings(tool)?
                .current
                .is_some_and(|r| r.selection != selection)
                && !confirm(
                    yes || confirmed,
                    &format!(
                        "Switch {} to {} on {} ({})?",
                        tool.label(),
                        model.escape_debug(),
                        s.name.escape_debug(),
                        s.id.escape_debug()
                    ),
                )?
            {
                return Ok(0);
            }
            store.select(tool, selection)?;
            println!("Selected {} ({}) / {}", s.name, s.id, model)
        }
        Action::History { tool, json } => {
            let entries = Nyx::new(&store)?.settings(tool)?.history;
            if json {
                println!("{}", serde_json::to_string(&entries)?)
            } else {
                for e in entries {
                    println!("{}\t{}\t{}", e.snapshot_id, e.created_at, e.selection.model)
                }
            }
        }
        Action::Restore {
            tool,
            snapshot,
            confirmed,
        } => {
            let nyx = Nyx::new(&store)?;
            if !(yes || confirmed) {
                let saved = nyx.settings(tool)?.history.into_iter()
                    .find(|entry| entry.snapshot_id == snapshot)
                    .context("Configuration snapshot not found in this deployment's history")?
                    .selection;
                if !confirm(false, &format!(
                    "Restore {} to {} on {} ({})?",
                    tool.label(), saved.model.escape_debug(), saved.name.escape_debug(),
                    saved.id.escape_debug()
                ))? {
                    return Ok(0);
                }
            }
            store.restore(tool, &nyx.base, &snapshot)?;
            println!("Configuration restored")
        }
        Action::Run { tool, arguments } => return launch_client(&store, tool, &arguments, None),
        Action::Open { tool, directory, repository, arguments } => {
            let project = project::Project { directory, repository };
            return launch_client(&store, tool, &arguments, Some(&project));
        }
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
    let code = match execute(App::parse()) {
        Ok(status) => status,
        Err(e) => {
            eprintln!("nyx-llm: {e:#}");
            1
        }
    };
    std::process::exit(code)
}
