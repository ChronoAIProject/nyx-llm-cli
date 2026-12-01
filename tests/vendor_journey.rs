//! Opt-in Docker acceptance. A real, privately installed vendor CLI must send the
//! selected model to the fixture through the shipped product's normal entry point.
#![cfg(target_os = "linux")]

use anyhow::{Context, Result, anyhow, bail, ensure};
use rand::{Rng, distributions::Alphanumeric};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, Read, Seek, SeekFrom},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::Duration,
};
use tiny_http::{Header, Method, Request, Response, Server};

const BIN: &str = "/usr/local/bin/nyx-llm";

struct Case {
    tool: &'static str,
    model: &'static str,
    protocol: &'static str,
    route: &'static str,
    flags: &'static [&'static str],
}
impl Case {
    fn selected() -> Result<Self> {
        Ok(match env::var("NYX_VENDOR_TOOL")?.as_str() {
            "codex" => Self {
                tool: "codex",
                model: "gpt-5.4",
                protocol: "openai_responses",
                route: "responses",
                flags: &["exec", "--skip-git-repo-check", "Reply OK"],
            },
            "claude" => Self {
                tool: "claude",
                model: "claude-sonnet-4-6",
                protocol: "anthropic_messages",
                route: "messages",
                flags: &["-p", "Reply OK"],
            },
            "agy" => Self {
                tool: "agy",
                model: "gemini-2.5-flash",
                protocol: "",
                route: "models/gemini-2.5-flash:streamGenerateContent",
                flags: &["-p", "Reply OK"],
            },
            _ => bail!("NYX_VENDOR_TOOL must be codex, claude or agy"),
        })
    }
}

enum Event {
    Delivered,
    Exit(io::Result<()>),
}

fn respond(req: Request, status: u16, json: Value) {
    let response = Response::from_string(json.to_string())
        .with_status_code(status)
        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap());
    let _ = req.respond(response);
}

struct Fixture<'a> {
    case: &'a Case,
    base: String,
    proxy: String,
    token: String,
}

impl Fixture<'_> {
    fn serve(&self, server: &Server, events: Sender<Event>) -> Vec<String> {
        let mut observed = Vec::new();
        let route = format!("{}/{}", self.proxy, self.case.route);
        let bearer = format!("Bearer {}", self.token);
        for mut req in server.incoming_requests() {
            let authorized = req
                .headers()
                .iter()
                .any(|h| h.field.equiv("Authorization") && h.value.as_str() == bearer);
            let path = req.url().split('?').next().unwrap_or("").to_owned();
            if req.method() == &Method::Get && path == "/api/v1/keys" && authorized {
                let row = json!({
                    "id":"chosen", "name":"Local fixture", "connected":true, "is_active":true,
                    "status":"active", "credential_binding":"user", "proxy_url":format!("{}{}/{{path}}",self.base,self.proxy),
                    "catalog_service_slug":if self.case.tool=="agy" {"llm-google-ai"} else {self.case.tool},
                    "inference":{"wire_protocol":self.case.protocol,"model_list":false}
                });
                respond(req, 200, json!({"keys":[row]}));
                continue;
            }
            let mut body = Vec::new();
            let model_matches = if req.method() == &Method::Post
                && req
                    .as_reader()
                    .take(4 * 1024 * 1024)
                    .read_to_end(&mut body)
                    .is_ok()
            {
                let parsed = serde_json::from_slice::<Value>(&body).ok();
                parsed.as_ref().is_some_and(|v| {
                    if self.case.tool == "agy" {
                        v.is_object() && path == route
                    } else {
                        v["model"] == self.case.model
                    }
                })
            } else {
                false
            };
            if observed.len() < 24 {
                // Never record query strings, headers or request bodies.
                observed.push(format!(
                    "{} {} (selected model={model_matches}, NyxID auth={authorized})",
                    req.method(),
                    path
                ));
            }
            if path == route && model_matches && authorized {
                let _ = events.send(Event::Delivered);
            }
            let status = if req.method() == &Method::Post {
                401
            } else {
                404
            };
            respond(
                req,
                status,
                json!({"error":{"message":"Docker fixture received request","type":"authentication_error"}}),
            );
        }
        observed
    }
}

// Keep the exited leader waitable until its group has been terminated. Its PID
// stays reserved while the fixture and the OS race to report the first event.
fn wait_for_exit(pid: i32) -> io::Result<()> {
    let mut info = std::mem::MaybeUninit::uninit();
    loop {
        if unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT,
            )
        } == 0
        {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

// The relay and some vendor helpers can create their own process groups. This
// dedicated, single-case live checker adopts them when their parent exits.
fn reap_adopted() -> Result<()> {
    loop {
        let mut children = BTreeSet::new();
        for task in fs::read_dir("/proc/self/task")? {
            let path = task?.path().join("children");
            let ids = match fs::read_to_string(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            for id in ids.split_whitespace() {
                children.insert(id.parse::<i32>()?);
            }
        }
        if children.is_empty() {
            return Ok(());
        }
        for pid in &children {
            let result = unsafe { libc::kill(*pid, libc::SIGKILL) };
            if result != 0 && io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
                return Err(io::Error::last_os_error().into());
            }
        }
        for pid in children {
            loop {
                if unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) } >= 0 {
                    break;
                }
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ECHILD) {
                    break;
                }
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err.into());
                }
            }
        }
    }
}

fn diagnostics(log: &mut fs::File, token: &str) -> Result<String> {
    let size = log.metadata()?.len();
    log.seek(SeekFrom::Start(size.saturating_sub(4096)))?;
    let mut bytes = Vec::new();
    log.take(4096).read_to_end(&mut bytes)?;
    // The first tail line may start halfway through a credential.
    let start = if size > 4096 {
        bytes
            .iter()
            .position(|b| *b == b'\n')
            .map_or(bytes.len(), |n| n + 1)
    } else {
        0
    };
    let tail = String::from_utf8_lossy(&bytes[start..]).replace(token, "[redacted]");
    // Include diagnostic messages but drop lines containing credentials or long
    // opaque values (including the relay's random per-process credential).
    Ok(tail
        .lines()
        .map(|line| {
            let low = line.to_ascii_lowercase();
            let sensitive = [
                "authorization",
                "bearer ",
                "api_key",
                "api-key",
                "api key",
                "token",
                "?key=",
                "&key=",
            ]
            .iter()
            .any(|word| low.contains(word))
                || line
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
                    .any(|v| v.len() >= 32);
            if sensitive {
                "[redacted]".into()
            } else {
                line.chars().filter(|c| !c.is_control()).collect()
            }
        })
        .collect::<Vec<String>>()
        .join("\n"))
}

fn stage(
    cmd: &mut Command,
    timeout: Duration,
    events: &Sender<Event>,
    incoming: &Receiver<Event>,
    log: &fs::File,
) -> Result<(Option<Event>, ExitStatus)> {
    let mut child = cmd
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .spawn()
        .context("failed to launch the product entry point")?;
    let pid = child.id() as i32;
    let signal = thread::scope(|scope| {
        scope.spawn(move || {
            let _ = events.send(Event::Exit(wait_for_exit(pid)));
        });
        let first = incoming.recv_timeout(timeout).ok();
        // The child still has its unreaped PID here, even if waitid observed exit.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
        first
    });
    let status = child.wait()?;
    reap_adopted()?;
    Ok((signal, status))
}

#[test]
#[ignore = "runs installed vendor software in the live Docker acceptance image"]
fn official_client_request() -> Result<()> {
    ensure!(
        Path::new("/.dockerenv").exists()
            && Path::new(BIN).is_file()
            && env::var_os("HOME").as_deref() == Some("/home/tester".as_ref()),
        "use the live Docker acceptance image"
    );
    ensure!(
        unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } == 0,
        "unable to adopt vendor helpers: {}",
        io::Error::last_os_error()
    );
    let case = Case::selected()?;
    let server = Arc::new(Server::http("127.0.0.1:0").map_err(io::Error::other)?);
    let fixture = Fixture {
        case: &case,
        base: format!("http://{}", server.server_addr()),
        proxy: format!("/api/v1/proxy/connection-{}", case.tool),
        token: rand::thread_rng()
            .sample_iter(&Alphanumeric)
            .take(43)
            .map(char::from)
            .collect(),
    };
    let dir = tempfile::tempdir()?;
    let mut log = tempfile::tempfile()?;
    let command = || {
        let mut cmd = Command::new(BIN);
        cmd.current_dir(dir.path())
            .env("NYXID_BASE_URL", &fixture.base)
            .env("NYXID_TOKEN", &fixture.token)
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("DISABLE_AUTOUPDATER", "1");
        cmd
    };
    let (tx, rx) = mpsc::channel();
    thread::scope(|scope| -> Result<()> {
        let worker = scope.spawn(|| fixture.serve(&server, tx.clone()));
        let journey = (|| -> Result<()> {
            let (configured, status) = stage(
                command().args([
                    "configure",
                    case.tool,
                    "--service",
                    "chosen",
                    "--model",
                    case.model,
                ]),
                Duration::from_secs(15),
                &tx,
                &rx,
                &log,
            )?;
            match configured {
                Some(Event::Exit(result)) => result?,
                _ => bail!("configure timed out after 15 s"),
            }
            ensure!(status.success(), "configure exited with {status}");
            let (observed, status) = stage(
                command().args(["run", case.tool]).args(case.flags),
                Duration::from_secs(60),
                &tx,
                &rx,
                &log,
            )?;
            match observed {
                Some(Event::Delivered) => Ok(()),
                Some(Event::Exit(result)) => {
                    result?;
                    bail!("client exited with {status} before the expected request");
                }
                None => bail!("client did not deliver the expected request within 60 s"),
            }
        })();
        server.unblock();
        let observed = worker
            .join()
            .map_err(|_| anyhow!("fixture worker panicked"))?;
        if let Err(error) = journey {
            let routes = observed.join("\n").replace(&fixture.token, "[redacted]");
            bail!(
                "{} expected POST {}/{} with model {}: {error:#}\nObserved requests:\n{}\nClient output:\n{}",
                case.tool,
                fixture.proxy,
                case.route,
                case.model,
                routes,
                diagnostics(&mut log, &fixture.token)?
            );
        }
        println!(
            "{} sent model {} to {}/{} with NyxID authentication",
            case.tool, case.model, fixture.proxy, case.route
        );
        Ok(())
    })
}

#[test]
fn stage_reaps_the_mock_vendors_detached_helper() -> Result<()> {
    const ROLE: &str = "NYX_JOURNEY_PROCESS_ROLE";
    const PID_FILE: &str = "NYX_JOURNEY_HELPER_PID_FILE";
    let mock = |role: &str| -> Result<Command> {
        let mut cmd = Command::new(env::current_exe()?);
        cmd.args(["--exact", "stage_reaps_the_mock_vendors_detached_helper"])
            .env(ROLE, role);
        Ok(cmd)
    };
    match env::var(ROLE).as_deref() {
        Ok("helper") => thread::park_timeout(Duration::from_secs(10)),
        Ok("vendor") => {
            // Emulate a vendor leaving a helper alive in a separate process group.
            let helper = mock("helper")?.process_group(0).spawn()?;
            fs::write(env::var(PID_FILE)?, helper.id().to_string())?;
        }
        _ => {
            ensure!(
                unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } == 0,
                "subreaper setup failed"
            );
            let work = tempfile::tempdir()?;
            let pidfile = work.path().join("helper.pid");
            let (tx, rx) = mpsc::channel();
            let (finished, status) = stage(
                mock("vendor")?.env(PID_FILE, &pidfile),
                Duration::from_secs(5),
                &tx,
                &rx,
                &tempfile::tempfile()?,
            )?;
            assert!(matches!(finished, Some(Event::Exit(Ok(())))) && status.success());
            let helper: i32 = fs::read_to_string(pidfile)?.parse()?;
            assert!(
                !Path::new(&format!("/proc/{helper}")).exists(),
                "unreaped vendor helper"
            );
        }
    }
    Ok(())
}
