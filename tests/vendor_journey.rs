//! Opt-in Docker acceptance. A real, globally installed vendor CLI must send the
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
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};
use tiny_http::{Header, Method, Request, Response, Server};

const BIN: &str = "/usr/local/bin/nyx-llm";
const REPLY: &str = "Nyx fixture reply delivered";
const SHARED_SLUG: &str = "shared";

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

fn reply_stream(case: &Case) -> String {
    let part = json!({"type":"output_text","text":REPLY,"annotations":[]});
    let message = json!({"type":"message","id":"msg_fixture","role":"assistant","status":"completed","content":[part]});
    let events = match case.tool {
        "codex" => vec![
            json!({"type":"response.created","response":{"id":"resp_fixture","object":"response","status":"in_progress","output":[]}}),
            json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"msg_fixture","role":"assistant","status":"in_progress","content":[]}}),
            json!({"type":"response.output_text.delta","item_id":"msg_fixture","output_index":0,"content_index":0,"delta":REPLY}),
            json!({"type":"response.output_item.done","output_index":0,"item":message}),
            json!({"type":"response.completed","response":{"id":"resp_fixture","object":"response","status":"completed","model":case.model,"output":[message]}}),
        ],
        "claude" => vec![
            json!({"type":"message_start","message":{"type":"message","id":"msg_fixture","role":"assistant","model":case.model,"content":[],"stop_reason":null,"usage":{"input_tokens":4,"output_tokens":0}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":REPLY}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":4}}),
            json!({"type":"message_stop"}),
        ],
        "agy" => vec![
            json!({"candidates":[{"index":0,"content":{"role":"model","parts":[{"text":REPLY}]},"finishReason":"STOP"}],"modelVersion":case.model}),
        ],
        _ => unreachable!(),
    };
    let mut stream = String::new();
    for event in events {
        if let Some(name) = event["type"].as_str() {
            stream.push_str(&format!("event: {name}\n"));
        }
        stream.push_str(&format!("data: {event}\n\n"));
    }
    stream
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
    fn serve(&self, server: &Server) -> (Vec<String>, bool) {
        let mut observed = Vec::new();
        let mut delivered = false;
        let route = format!("{}/{}", self.proxy, self.case.route);
        let bearer = format!("Bearer {}", self.token);
        for mut req in server.incoming_requests() {
            let authorized = req
                .headers()
                .iter()
                .any(|h| h.field.equiv("Authorization") && h.value.as_str() == bearer);
            let (path, query) = req.url().split_once('?').unwrap_or((req.url(), ""));
            if req.method() == &Method::Get && path == "/api/v1/keys" && authorized {
                let row = |id: &str| {
                    json!({
                        "id":id, "slug":SHARED_SLUG, "name":"Local fixture", "connected":true, "is_active":true,
                        "status":"active", "credential_binding":"user", "proxy_url":format!("{}{}/{{path}}",self.base,self.proxy),
                        "catalog_service_slug":if self.case.tool=="agy" {"llm-google-ai"} else {self.case.tool},
                        "inference":{"wire_protocol":self.case.protocol,"model_list":false}
                    })
                };
                respond(req, 200, json!({"keys":[row("other"), row("chosen")]}));
                continue;
            }
            let instance_matches = url::form_urlencoded::parse(query.as_bytes())
                .filter_map(|(key, value)| (key == "_nyxid_via").then_some(value))
                .eq(["chosen"]);
            let path = path.to_owned();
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
                    "{} {} (selected model={model_matches}, selected instance={instance_matches}, NyxID auth={authorized})",
                    req.method(),
                    path
                ));
            }
            if path == route && instance_matches && model_matches && authorized {
                let response = Response::from_string(reply_stream(self.case))
                    .with_header(Header::from_bytes("Content-Type", "text/event-stream").unwrap());
                if req.respond(response).is_ok() {
                    delivered = true;
                }
                continue;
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
        (observed, delivered)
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
    output: &fs::File,
    log: &fs::File,
) -> Result<ExitStatus> {
    let mut child = cmd
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(log.try_clone()?)
        .spawn()
        .context("failed to launch the product entry point")?;
    let pid = child.id() as i32;
    let (events, incoming) = mpsc::channel();
    let signal = thread::scope(|scope| {
        scope.spawn(move || {
            let _ = events.send(wait_for_exit(pid));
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
    signal.context(format!(
        "client did not exit within {} seconds",
        timeout.as_secs()
    ))??;
    Ok(status)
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
        proxy: format!("/api/v1/proxy/s/{SHARED_SLUG}"),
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
    let mut output = tempfile::tempfile()?;
    thread::scope(|scope| -> Result<()> {
        let worker = scope.spawn(|| fixture.serve(&server));
        let journey = (|| -> Result<()> {
            let status = stage(
                command().args([
                    "configure",
                    case.tool,
                    "--service",
                    "chosen",
                    "--model",
                    case.model,
                ]),
                Duration::from_secs(15),
                &log,
                &log,
            )?;
            ensure!(status.success(), "configure exited with {status}");
            let status = stage(
                command().args(["run", case.tool]).args(case.flags),
                Duration::from_secs(60),
                &output,
                &log,
            )?;
            ensure!(status.success(), "client exited with {status}");
            let text = diagnostics(&mut output, &fixture.token)?;
            ensure!(
                text.contains(REPLY),
                "expected reply on client stdout, got {text:?}"
            );
            Ok(())
        })();
        server.unblock();
        let (observed, delivered) = worker
            .join()
            .map_err(|_| anyhow!("fixture worker panicked"))?;
        if let Err(error) = journey.and_then(|()| {
            ensure!(delivered, "client never sent the expected request");
            Ok(())
        }) {
            let routes = observed.join("\n").replace(&fixture.token, "[redacted]");
            bail!(
                "{} expected POST {}/{} for instance chosen with model {}: {error:#}\nObserved requests:\n{}\nClient output:\n{}",
                case.tool,
                fixture.proxy,
                case.route,
                case.model,
                routes,
                diagnostics(&mut log, &fixture.token)?
            );
        }
        println!(
            "{} sent model {} to {}/{} for instance chosen with NyxID authentication, printed the fixture reply and exited successfully",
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
            let status = stage(
                mock("vendor")?.env(PID_FILE, &pidfile),
                Duration::from_secs(5),
                &tempfile::tempfile()?,
                &tempfile::tempfile()?,
            )?;
            assert!(status.success());
            let helper: i32 = fs::read_to_string(pidfile)?.parse()?;
            assert!(
                !Path::new(&format!("/proc/{helper}")).exists(),
                "unreaped vendor helper"
            );
        }
    }
    Ok(())
}
