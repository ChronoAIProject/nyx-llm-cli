use std::{
    env,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        io::AsRawFd,
        net::UnixDatagram,
        process::{CommandExt, ExitStatusExt},
    },
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicI32, Ordering},
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use percent_encoding::percent_decode_str;
use rand::{Rng, distributions::Alphanumeric};
use serde::{Deserialize, Serialize};
use serde_json::json;
use subtle::ConstantTimeEq;
use tiny_http::{Method, Request, Response, Server, StatusCode};
use url::{Url, form_urlencoded};

use crate::{
    nyx::{Nyx, PLATFORM_ID, http_agent, platform_endpoint, validate_endpoint},
    state::{Selection, Store, Tool},
    tools::isolated,
};

/// Run the user's executable in its normal working directory. Vendor settings
/// and writes for this invocation belong to a fresh session configuration.
pub fn run_profile(store: &Store, tool: Tool, profile: &str, args: &[String]) -> Result<i32> {
    tool.catalog()?;
    store.update_due(tool)?;
    let _lock = store.shared_lock(tool)?;
    let executable = store.binary(tool)?;
    // Codex refuses to create its executable helpers under the system temp directory.
    let home = tempfile::Builder::new()
        .prefix("session-")
        .tempdir_in(store.dir(tool))?;
    store.stage_profile(tool, profile, home.path())?;
    let mut cmd = Command::new(executable);
    // Retain runtime dependencies and provider credentials exported by the user.
    // The named settings live in the temporary HOME, even if the calling shell
    // points a vendor-specific settings directory at the live configuration.
    cmd.env("HOME", home.path());
    for (key, dir) in [
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_STATE_HOME", ".local/state"),
        ("XDG_DATA_HOME", ".local/share"),
        ("XDG_CACHE_HOME", ".cache"),
        ("CODEX_HOME", ".codex"),
        ("CLAUDE_CONFIG_DIR", ".claude"),
        ("AGY_CONFIG_DIR", ".gemini/antigravity-cli"),
    ] {
        cmd.env(key, home.path().join(dir));
    }
    foreground(cmd.args(args)).with_context(|| format!("Could not launch {}", tool.label()))
}

pub fn run(
    store: &Store,
    tool: Tool,
    args: &[String],
    displayed: Option<&str>,
    project: Option<&crate::project::Project>,
) -> Result<i32> {
    tool.catalog()?;
    store.update_due(tool)?;
    let _lock = store.shared_lock(tool)?;
    let binary = store.binary(tool)?;
    let nyx = Nyx::new(store)?;
    let current = nyx.settings(tool)?.current;
    ensure!(
        displayed.is_none_or(|id| current.as_ref().is_some_and(|r| r.snapshot_id == id)),
        "Selection changed. Review the current model before launching."
    );
    let revision = current.context("Select a connection and model first")?;
    let mut selected = revision.selection;
    selected.endpoint = validate_endpoint(&nyx.base, &selected.endpoint)?;
    let token = nyx.token()?;
    // A saved key can have been revoked since model selection. Check before
    // cloning or starting a process, neither of which can be retried safely.
    if !crate::nyx::using_env_token() {
        nyx.check_sign_in()?;
    }
    let home = store.dir(tool).join("runtime-home");
    let mut cmd = isolated(&binary, &home)?;
    if let Some(project) = project {
        cmd.current_dir(project.prepare(foreground)?);
        if project.repository.is_some() {
            ensure!(
                Nyx::new(store)?.settings(tool)?.current.is_some_and(|r| r.snapshot_id == revision.snapshot_id),
                "Selection changed during cloning. Review the model and open the cloned folder."
            );
        }
    }
    let _relay = match tool {
        Tool::Codex => {
            codex_options(&mut cmd, &selected, &token);
            None
        }
        Tool::Claude | Tool::Agy => {
            let relay = Relay::start(tool, &selected, token, &home)?;
            let local = &relay.client;
            for name in ["no_proxy", "NO_PROXY"] {
                let original = env::var(name).unwrap_or_default();
                cmd.env(name, format!("127.0.0.1,localhost,::1,{original}"));
            }
            if tool == Tool::Claude {
                cmd.env("ANTHROPIC_BASE_URL", &local.endpoint)
                    .env("ANTHROPIC_AUTH_TOKEN", &local.key)
                    .env("ANTHROPIC_MODEL", &selected.model)
                    .env("DISABLE_AUTOUPDATER", "1")
                    .arg("--settings")
                    .arg(json!({"env": {"ANTHROPIC_BASE_URL": local.endpoint, "ANTHROPIC_API_KEY": ""}}).to_string())
                    .arg("--model")
                    .arg(&selected.model);
            } else {
                let model = if selected.id == PLATFORM_ID {
                    selected.model.strip_prefix("nyxid/").context("Invalid platform model")?
                } else {
                    &selected.model
                };
                agy_options(&mut cmd, model, local);
            }
            Some(relay)
        }
        Tool::Nyxid => unreachable!(),
    };
    foreground(cmd.args(args)).with_context(|| format!("Could not launch {}", tool.label()))
}

fn agy_options(cmd: &mut Command, model: &str, local: &Client) {
    let label = format!("NyxID · {model}");
    let settings = json!({
        "modelProvider": "gemini",
        "model": label,
        "customModelsConfig": {"customModels": {"nyx-llm-selected": {
            "label": label, "modelName": format!("gemini-api://models/{model}")
        }}}
    });
    // agy keeps conversation history in its private HOME. Its session override
    // scopes the model registry to this invocation, including concurrent runs.
    cmd.env("GOOGLE_GEMINI_BASE_URL", &local.endpoint)
        .env("GEMINI_API_KEY", &local.key)
        .arg("--settings")
        .arg(settings.to_string())
        .args(["--model", "nyx-llm-selected"]);
}

fn codex_options(cmd: &mut Command, selected: &Selection, token: &str) {
    for (name, value) in [
        ("model_provider", "nyxid"),
        ("model", selected.model.as_str()),
        ("model_providers.nyxid.name", "NyxID"),
        ("model_providers.nyxid.base_url", selected.endpoint.as_str()),
        ("model_providers.nyxid.wire_api", "responses"),
        ("model_providers.nyxid.env_key", "NYXID_TOKEN"),
    ] {
        cmd.arg("-c")
            .arg(format!("{name}={}", toml::Value::String(value.to_owned())));
    }
    if selected.pin_instance {
        cmd.arg("-c").arg(format!(
            "model_providers.nyxid.query_params._nyxid_via={}",
            toml::Value::String(selected.id.clone())
        ));
    }
    cmd.env("NYXID_TOKEN", token);
}

// Keep the vendor in the foreground process group with inherited terminal I/O.
// Transmit explicit signals to the child while blocking on child/OS events.
// The datagram pair lives for the process so an in-flight signal handler can
// safely complete its write after the previous dispositions are restored.
static SIGNAL_SOCKETS: Mutex<Option<(UnixDatagram, UnixDatagram)>> = Mutex::new(None);
static SIGNAL_FD: AtomicI32 = AtomicI32::new(-1);
extern "C" fn signal_event(signal: i32, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    #[cfg(target_os = "linux")]
    // A terminal-generated signal already went to the whole foreground group.
    if !info.is_null() && signal != libc::SIGCHLD && unsafe { (*info).si_code } == libc::SI_KERNEL {
        return;
    }
    let _ = info;
    let byte = signal as u8;
    // write(2) to a nonblocking local socket is async-signal-safe.
    unsafe {
        libc::write(
            SIGNAL_FD.load(Ordering::Relaxed),
            (&byte as *const u8).cast(),
            1,
        );
    }
}

struct SignalScope(Vec<(i32, libc::sigaction)>);
impl Drop for SignalScope {
    fn drop(&mut self) {
        for (signal, old) in self.0.drain(..).rev() {
            unsafe {
                libc::sigaction(signal, &old, std::ptr::null_mut());
            }
        }
    }
}

fn foreground(command: &mut Command) -> Result<i32> {
    let mut sockets = SIGNAL_SOCKETS
        .lock()
        .map_err(|_| anyhow::anyhow!("Could not initialize the signal channel"))?;
    if sockets.is_none() {
        let (tx, rx) = UnixDatagram::pair()?;
        tx.set_nonblocking(true)?;
        SIGNAL_FD.store(tx.as_raw_fd(), Ordering::Relaxed);
        *sockets = Some((tx, rx));
    }
    let (_, rx) = sockets.as_ref().unwrap();
    rx.set_nonblocking(true)?;
    let mut signal = [0];
    while rx.recv(&mut signal).is_ok() {}
    rx.set_nonblocking(false)?;
    let mut scope = SignalScope(Vec::new());
    for sig in [
        libc::SIGHUP,
        libc::SIGINT,
        libc::SIGQUIT,
        libc::SIGTERM,
        libc::SIGCHLD,
    ] {
        // POSIX initializes sigaction with an empty signal mask.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = signal_event as *const () as usize;
        action.sa_flags = libc::SA_RESTART | libc::SA_SIGINFO;
        let mut old = unsafe { std::mem::zeroed() };
        if unsafe {
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(sig, &action, &mut old)
        } != 0
        {
            return Err(io::Error::last_os_error().into());
        }
        scope.0.push((sig, old));
    }
    let mut child = command.spawn()?;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)));
        }
        match rx.recv(&mut signal) {
            Ok(_) if signal[0] as i32 != libc::SIGCHLD => {
                // Only this loop can reap the child and release its PID.
                unsafe {
                    libc::kill(child.id() as i32, signal[0] as i32);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.into());
            }
            _ => (),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Upstream {
    platform_model: Option<String>,
    instance: Option<String>,
    tool: String,
    base: String,
    endpoint: String,
    token: String,
}

#[derive(Serialize, Deserialize)]
struct Client {
    endpoint: String,
    key: String,
}

// Closing stdin stops the relay even if the parent dies. Process isolation also
// lets outstanding HTTPS reads and SSE streams end promptly when the CLI exits.
struct Relay {
    process: Child,
    client: Client,
}
impl Relay {
    fn start(
        tool: Tool,
        selected: &Selection,
        token: String,
        home: &std::path::Path,
    ) -> Result<Self> {
        let mut relay = Self {
            process: isolated(env::current_exe()?, home)?
                .arg("__nyx-relay")
                .process_group(0)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?,
            client: Client {
                endpoint: String::new(),
                key: String::new(),
            },
        };
        let input = relay.process.stdin.as_mut().context("Could not initialize the relay")?;
        let config = Upstream {
            platform_model: (tool == Tool::Agy && selected.id == PLATFORM_ID)
                .then(|| selected.model.clone()),
            instance: selected.pin_instance.then(|| selected.id.clone()),
            tool: tool.name().into(),
            base: selected.base.clone(),
            endpoint: selected.endpoint.clone(),
            token,
        };
        serde_json::to_writer(&mut *input, &config)?;
        input.write_all(b"\n")?;
        let mut line = String::new();
        BufReader::new(relay.process.stdout.take().context("Could not read from the relay")?)
            .read_line(&mut line)?;
        relay.client = serde_json::from_str(&line).context("The local relay failed to start")?;
        Ok(relay)
    }
}
impl Drop for Relay {
    fn drop(&mut self) {
        drop(self.process.stdin.take());
        let _ = self.process.wait();
    }
}

pub fn serve_relay() -> Result<()> {
    let mut input = io::stdin().lock();
    let mut line = String::new();
    input.read_line(&mut line)?;
    let upstream: Upstream = serde_json::from_str(&line).context("Missing relay startup parameters")?;
    let prefix = match upstream.tool.as_str() {
        "claude" => "/v1/",
        "agy" => "/v1beta/",
        _ => bail!("Unsupported relay protocol"),
    };
    let endpoint = validate_endpoint(&upstream.base, &upstream.endpoint)?;
    if upstream.platform_model.is_some() {
        ensure!(
            upstream.tool == "agy" && endpoint == platform_endpoint(&upstream.base)
                && upstream.instance.is_none(),
            "Invalid platform route"
        );
    }
    let server = Server::http("127.0.0.1:0").map_err(io::Error::other)?;
    let address = server.server_addr().to_ip().context("Could not bind a local port")?;
    let key: String = rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(43)
        .map(char::from)
        .collect();
    let config = Arc::new(Routing {
        platform_model: upstream.platform_model,
        instance: upstream.instance,
        agent: http_agent()?
            .timeout_connect(Duration::from_secs(20))
            .timeout_read(Duration::from_secs(300))
            .timeout_write(Duration::from_secs(300))
            .build(),
        endpoint: Url::parse(&endpoint)?,
        prefix,
        key: key.clone(),
        token: upstream.token,
    });
    thread::spawn(move || {
        for request in server.incoming_requests() {
            let config = Arc::clone(&config);
            thread::spawn(move || config.forward(request));
        }
    });
    serde_json::to_writer(
        io::stdout().lock(),
        &Client {
            endpoint: format!("http://{address}"),
            key,
        },
    )?;
    println!();
    io::stdout().flush()?;
    io::copy(&mut input, &mut io::sink())?;
    Ok(())
}

struct Routing {
    platform_model: Option<String>,
    instance: Option<String>,
    agent: ureq::Agent,
    endpoint: Url,
    prefix: &'static str,
    key: String,
    token: String,
}

impl Routing {
    fn accepts_key(&self, value: &str) -> bool {
        bool::from(self.key.as_bytes().ct_eq(value.as_bytes()))
    }

    fn destination(&self, request: &Request) -> Result<Url, u16> {
        let raw = request.url();
        let (path, query) = raw.split_once('?').unwrap_or((raw, ""));
        let header_key = request.headers().iter().any(|header| {
            let value = header.value.as_str();
            if header.field.equiv("Authorization") {
                value
                    .strip_prefix("Bearer ")
                    .is_some_and(|key| self.accepts_key(key))
            } else {
                (header.field.equiv("x-api-key") || header.field.equiv("x-goog-api-key"))
                    && self.accepts_key(value)
            }
        });
        let query_key = self.prefix == "/v1beta/"
            && form_urlencoded::parse(query.as_bytes())
                .any(|(name, value)| name == "key" && self.accepts_key(&value));
        if !(header_key || query_key) {
            return Err(403);
        }
        if !matches!(request.method(), Method::Get | Method::Post) {
            return Err(405);
        }
        let suffix = path.strip_prefix(self.prefix).ok_or(404u16)?;
        if raw.contains('#')
            || suffix.is_empty()
            || suffix.split('/').any(|segment| {
                let decoded: Vec<u8> = percent_decode_str(segment).collect();
                decoded.is_empty()
                    || decoded == b"."
                    || decoded == b".."
                    || decoded.iter().any(|c| {
                        c.is_ascii_control() || matches!(c, b'/' | b'\\' | b'%' | b'?' | b'#')
                    })
            })
        {
            return Err(404);
        }
        if let Some(model) = &self.platform_model {
            let Some((requested, op)) = suffix.split_once(':') else {
                return Err(404);
            };
            if request.method() != &Method::Post
                || !matches!(op, "streamGenerateContent" | "generateContent")
                || requested.strip_prefix("models/") != model.strip_prefix("nyxid/")
                || !model.starts_with("nyxid/")
            {
                return Err(404);
            }
            return Ok(self.endpoint.clone());
        }
        let mut target = self.endpoint.clone();
        target.set_path(&format!(
            "{}/{}",
            self.endpoint.path().trim_end_matches('/'),
            suffix
        ));
        let params = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(
                form_urlencoded::parse(query.as_bytes())
                    .filter(|(k, _)| k != "key" && k != "_nyxid_via"),
            )
            .finish();
        if !params.is_empty() {
            target.set_query(Some(&params));
        }
        if let Some(id) = &self.instance {
            target.query_pairs_mut().append_pair("_nyxid_via", id);
        }
        Ok(target)
    }

    fn forward(&self, mut request: Request) {
        let target = match self.destination(&request) {
            Ok(target) => target,
            Err(status) => {
                let _ = request.respond(Response::empty(status));
                return;
            }
        };
        if request
            .headers()
            .iter()
            .any(|h| h.field.equiv("Transfer-Encoding"))
        {
            let _ = request.respond(Response::empty(411));
            return;
        }
        if let Some(model) = &self.platform_model {
            let send = self.agent.post(target.as_str())
                .set("Authorization", &format!("Bearer {}", self.token));
            crate::platform::forward(request, send, model);
            return;
        }
        let mut send = self
            .agent
            .request(request.method().as_str(), target.as_str());
        let connection: Vec<&str> = request
            .headers()
            .iter()
            .filter(|h| h.field.equiv("Connection"))
            .flat_map(|h| h.value.as_str().split(',').map(str::trim))
            .collect();
        for header in request.headers() {
            let name = header.field.as_str().as_str();
            if forward_header(name, &connection) {
                send = send.set(name, header.value.as_str());
            }
        }
        send = send
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Accept-Encoding", "identity");
        let result = match request.body_length() {
            Some(n) if n > 0 => send
                .set("Content-Length", &n.to_string())
                .send(request.as_reader()),
            _ => send.call(),
        };
        let upstream = match result {
            Ok(r) | Err(ureq::Error::Status(_, r)) if !(300..400).contains(&r.status()) => r,
            _ => {
                let _ = request.respond(Response::empty(502));
                return;
            }
        };
        let _ = stream_response(request, upstream);
    }
}

fn forward_header(name: &str, connection: &[&str]) -> bool {
    !connection.iter().any(|x| name.eq_ignore_ascii_case(x))
        && !matches!(
            name.to_ascii_lowercase().as_str(),
            "host"
                | "connection"
                | "keep-alive"
                | "proxy-connection"
                | "transfer-encoding"
                | "te"
                | "trailer"
                | "upgrade"
                | "content-length"
                | "expect"
                | "authorization"
                | "proxy-authorization"
                | "proxy-authenticate"
                | "cookie"
                | "set-cookie"
                | "x-api-key"
                | "x-goog-api-key"
                | "forwarded"
                | "x-forwarded-host"
        )
}

fn stream_response(request: Request, upstream: ureq::Response) -> io::Result<()> {
    let chunked = request.http_version().1 >= 1;
    let mut writer = request.into_writer();
    let code = StatusCode(upstream.status());
    let version = if chunked { "1.1" } else { "1.0" };
    write!(
        writer,
        "HTTP/{version} {} {}\r\n",
        code.0,
        code.default_reason_phrase()
    )?;
    let connection: Vec<&str> = upstream
        .all("Connection")
        .into_iter()
        .flat_map(|v| v.split(',').map(str::trim))
        .collect();
    let mut names = upstream.headers_names();
    names.sort_unstable();
    names.dedup();
    for name in names
        .iter()
        .filter(|name| forward_header(name, &connection))
    {
        for value in upstream.all(name) {
            if !value.contains(['\r', '\n']) {
                write!(writer, "{name}: {value}\r\n")?;
            }
        }
    }
    if code.0 == 204 {
        writer.write_all(b"\r\n")?;
        return writer.flush();
    }
    if chunked {
        writer.write_all(b"Transfer-Encoding: chunked\r\n\r\n")?;
    } else {
        writer.write_all(b"Connection: close\r\n\r\n")?;
    }
    writer.flush()?;
    let mut body = upstream.into_reader();
    let mut buffer = [0; 16 * 1024];
    loop {
        let n = body.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        if chunked {
            write!(writer, "{n:x}\r\n")?;
        }
        writer.write_all(&buffer[..n])?;
        if chunked {
            writer.write_all(b"\r\n")?;
        }
        writer.flush()?;
    }
    if chunked {
        writer.write_all(b"0\r\n\r\n")?;
    }
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_http::{Header, TestRequest};

    fn routing(base: &str, prefix: &'static str) -> Routing {
        Routing {
            platform_model: None,
            instance: None,
            agent: http_agent().unwrap().build(),
            endpoint: Url::parse(base).unwrap(),
            prefix,
            key: "session-key".into(),
            token: "upstream-key".into(),
        }
    }

    #[test]
    fn platform_model_is_bound_to_the_selected_gateway() {
        let url = "https://nyx.example/api/v1/llm/gateway/v1/chat/completions";
        let mut route = routing(url, "/v1beta/");
        route.platform_model = Some("nyxid/gemini-test".into());
        let request = |model: &str| {
            let path = format!("/v1beta/models/{model}:streamGenerateContent?key=session-key&_nyxid_via=other&alt=sse");
            Request::from(TestRequest::new().with_method(Method::Post).with_path(&path))
        };
        assert_eq!(route.destination(&request("gemini-test")).unwrap().as_str(), url);
        assert_eq!(route.destination(&request("gemini-other")), Err(404));
        assert_eq!(route.destination(&request("../models/gemini-test")), Err(404));
        let unauthorized = Request::from(TestRequest::new()
            .with_method(Method::Post)
            .with_path("/v1beta/models/gemini-test:generateContent"));
        assert_eq!(route.destination(&unauthorized), Err(403));
    }

    #[test]
    fn selected_origin_and_credentials() {
        let mut routing = routing("https://nyx.example/api/v1/proxy/s/team", "/v1beta/");
        routing.instance = Some("chosen".into());
        let request = |path: &str| Request::from(TestRequest::new().with_path(path));
        let model = "/v1beta/models/example:streamGenerateContent";
        assert_eq!(routing.destination(&request(model)), Err(403));
        let target = routing
            .destination(&request(&format!(
                "{model}?key=session-key&alt=sse&_nyxid_via=other&tag=x&tag=y"
            )))
            .unwrap();
        assert_eq!(
            target.as_str(),
            "https://nyx.example/api/v1/proxy/s/team/models/example:streamGenerateContent?alt=sse&tag=x&tag=y&_nyxid_via=chosen"
        );
        for path in [
            "/v1/messages",
            "https://other.example/v1beta/models",
            "/v1beta/../other",
            "/v1beta/%2e%2e/other",
            "/v1beta/a%2fb",
            "/v1beta/%252e%252e/other",
            "/v1beta/a\\b",
            "/v1beta//other.example/path",
        ] {
            assert_eq!(
                routing.destination(&request(&format!("{path}?key=session-key"))),
                Err(404),
                "{path}"
            );
        }
        let claude = Routing {
            prefix: "/v1/",
            ..routing
        };
        assert_eq!(
            claude.destination(&request("/v1/messages?key=session-key")),
            Err(403)
        );
        let header = Header::from_bytes("Authorization", "Bearer session-key").unwrap();
        let request = TestRequest::new()
            .with_path("/v1/messages?beta=true&_nyxid_via=other")
            .with_header(header)
            .into();
        assert_eq!(
            claude.destination(&request).unwrap().as_str(),
            "https://nyx.example/api/v1/proxy/s/team/messages?beta=true&_nyxid_via=chosen"
        );
    }

    fn local_server() -> Result<(Server, String)> {
        let server = Server::http("127.0.0.1:0").map_err(io::Error::other)?;
        let url = format!("http://{}", server.server_addr());
        Ok((server, url))
    }

    #[test]
    fn platform_relay_uses_only_the_gateway_credential_and_protects_errors() -> Result<()> {
        let (upstream, url) = local_server()?;
        let (relay, endpoint) = local_server()?;
        let mut route = routing(&platform_endpoint(&url), "/v1beta/");
        route.platform_model = Some("nyxid/example".into());
        let proxy = thread::spawn(move || -> Result<()> {
            for _ in 0..2 {
                route.forward(relay.recv_timeout(Duration::from_secs(5))?.context("relay timeout")?);
            }
            Ok(())
        });
        let server = thread::spawn(move || -> Result<()> {
            for status in [200, 403] {
                let mut call = upstream.recv_timeout(Duration::from_secs(5))?.context("upstream timeout")?;
                assert_eq!(call.url(), "/api/v1/llm/gateway/v1/chat/completions");
                assert!(call.headers().iter().any(|h| h.field.equiv("Authorization") && h.value == "Bearer upstream-key"));
                assert!(!call.headers().iter().any(|h| h.field.equiv("x-goog-api-key") || h.field.equiv("Cookie")));
                let input: serde_json::Value = serde_json::from_reader(call.as_reader())?;
                assert_eq!(input["model"],"nyxid/example");
                assert_eq!(input["messages"][0]["content"],"hi");
                let output = if status == 200 {
                    json!({"model":"nyxid/example","choices":[{"finish_reason":"stop","message":{"content":"answer"}}]})
                } else {
                    json!({"error":"private-upstream-details"})
                };
                call.respond(Response::from_string(output.to_string()).with_status_code(status))?;
            }
            Ok(())
        });
        let post = || ureq::post(&format!("{endpoint}/v1beta/models/example:streamGenerateContent?alt=sse"))
            .set("Cookie","private")
            .set("x-goog-api-key","session-key")
            .send_json(json!({"contents":[{"role":"user","parts":[{"text":"hi"}]}]}));
        let reply = post()?;
        assert_eq!(reply.content_type(), "text/event-stream");
        let event = reply.into_string()?;
        let body: serde_json::Value = serde_json::from_str(event.strip_prefix("data: ").unwrap())?;
        assert_eq!(body["candidates"][0]["content"]["parts"][0]["text"], "answer");
        let Err(ureq::Error::Status(403, denied)) = post() else { bail!("expected refusal") };
        assert!(!denied.into_string()?.contains("private-upstream-details"));
        proxy.join().unwrap()?;
        server.join().unwrap()?;
        Ok(())
    }

    #[test]
    fn live_stream_and_header_filtering() -> Result<()> {
        let (upstream, url) = local_server()?;
        let routing = routing(&format!("{url}/proxy/team"), "/v1/");
        let (relay, endpoint) = local_server()?;
        let (release, next_event) = std::sync::mpsc::channel();
        let producer = thread::spawn(move || -> Result<()> {
            let mut req = upstream.recv()?;
            assert_eq!(req.url(), "/proxy/team/messages?beta=true");
            let header = |name: &'static str| {
                req.headers()
                    .iter()
                    .find(|h| h.field.equiv(name))
                    .map(|h| h.value.as_str())
            };
            assert_eq!(header("Authorization"), Some("Bearer upstream-key"));
            assert_eq!(header("anthropic-version"), Some("2023-06-01"));
            for hidden in [
                "Cookie",
                "Proxy-Authorization",
                "x-api-key",
                "connection-private",
            ] {
                assert_eq!(header(hidden), None, "{hidden}");
            }
            let mut body = String::new();
            req.as_reader().read_to_string(&mut body)?;
            assert_eq!(body, "{\"stream\":true}");
            let mut out = req.into_writer();
            out.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nSet-Cookie: private=x\r\nTransfer-Encoding: chunked\r\n\r\n9\r\ndata: 1\n\n\r\n")?;
            out.flush()?;
            next_event.recv_timeout(Duration::from_secs(5))?;
            out.write_all(b"9\r\ndata: 2\n\n\r\n0\r\n\r\n")?;
            out.flush()?;
            Ok(())
        });
        let forwarder = thread::spawn(move || {
            routing.forward(relay.recv().unwrap());
        });
        let response = ureq::post(&format!("{endpoint}/v1/messages?beta=true"))
            .timeout(Duration::from_secs(5))
            .set("x-api-key", "session-key")
            .set("Cookie", "private=x")
            .set("Proxy-Authorization", "local")
            .set("Connection", "connection-private")
            .set("connection-private", "local")
            .set("anthropic-version", "2023-06-01")
            .send_string("{\"stream\":true}")?;
        assert_eq!(response.header("Content-Type"), Some("text/event-stream"));
        assert_eq!(response.header("Set-Cookie"), None);
        let mut reader = response.into_reader();
        let mut first = [0; 9];
        reader.read_exact(&mut first)?;
        assert_eq!(&first, b"data: 1\n\n");
        release.send(())?;
        let mut rest = String::new();
        reader.read_to_string(&mut rest)?;
        assert_eq!(rest, "data: 2\n\n");
        producer.join().unwrap()?;
        forwarder.join().unwrap();
        Ok(())
    }

    #[test]
    fn redirect_is_reported_without_following() -> Result<()> {
        let (upstream, url) = local_server()?;
        let routing = routing(&url, "/v1/");
        let (relay, endpoint) = local_server()?;
        let (redirected, second_origin) = local_server()?;
        let redirected = Arc::new(redirected);
        let observer = Arc::clone(&redirected);
        let recipient = thread::spawn(move || {
            if let Ok(req) = observer.recv() {
                req.respond(Response::empty(200)).unwrap();
                true
            } else {
                false
            }
        });
        let producer = thread::spawn(move || {
            let req = upstream.recv().unwrap();
            let redirect = Response::empty(307)
                .with_header(Header::from_bytes("Location", second_origin).unwrap());
            req.respond(redirect).unwrap();
        });
        let forwarder = thread::spawn(move || {
            routing.forward(relay.recv().unwrap());
        });
        let result = ureq::get(&format!("{endpoint}/v1/messages"))
            .set("x-api-key", "session-key")
            .call();
        redirected.unblock();
        producer.join().unwrap();
        forwarder.join().unwrap();
        assert!(!recipient.join().unwrap());
        assert!(matches!(result, Err(ureq::Error::Status(502, _))));
        Ok(())
    }

    #[test]
    fn foreground_preserves_signal_exit_code() -> Result<()> {
        // Re-enter this Rust test as the wrapper and as the mock vendor. The
        // datagram marks the point at which the vendor can receive SIGTERM.
        const ROLE: &str = "NYX_TEST_SIGNAL_ROLE";
        const READY: &str = "NYX_TEST_SIGNAL_READY";
        let nested = |role: &str| -> Result<Command> {
            let mut cmd = Command::new(env::current_exe()?);
            cmd.args([
                "--exact",
                "launch::tests::foreground_preserves_signal_exit_code",
            ])
            .env(ROLE, role)
            .stdout(Stdio::null());
            Ok(cmd)
        };
        match env::var(ROLE).as_deref() {
            Ok("vendor") => {
                UnixDatagram::unbound()?.send_to(b"ready", env::var(READY)?)?;
                thread::park_timeout(Duration::from_secs(5));
                std::process::exit(96);
            }
            Ok("wrapper") => {
                thread::spawn(|| {
                    thread::park_timeout(Duration::from_secs(7));
                    std::process::exit(97);
                });
                std::process::exit(foreground(&mut nested("vendor")?)?);
            }
            _ => {
                let dir = tempfile::tempdir()?;
                let path = dir.path().join("ready");
                let ready = UnixDatagram::bind(&path)?;
                ready.set_read_timeout(Some(Duration::from_secs(5)))?;
                let mut wrapper = nested("wrapper")?.env(READY, &path).spawn()?;
                let mut message = [0; 5];
                ready.recv(&mut message)?;
                assert_eq!(&message, b"ready");
                assert_eq!(unsafe { libc::kill(wrapper.id() as i32, libc::SIGTERM) }, 0);
                assert_eq!(wrapper.wait()?.code(), Some(128 + libc::SIGTERM));
            }
        }
        Ok(())
    }
    #[test]
    fn concurrent_agy_options_use_independent_registries_in_one_home() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let settings = dir.path().join(".gemini/antigravity-cli/settings.json");
        std::fs::create_dir_all(settings.parent().unwrap())?;
        std::fs::write(&settings, br#"{"colorScheme":"dark"}"#)?;
        thread::scope(|scope| -> Result<()> {
            let handles: Vec<_> = ["model-a", "model-b"]
                .into_iter()
                .map(|model| {
                    let home = dir.path();
                    scope.spawn(move || -> Result<()> {
                        let client = Client {
                            endpoint: "http://127.0.0.1:1234".into(),
                            key: "private-key".into(),
                        };
                        let mut command = isolated("mock-agy", home)?;
                        agy_options(&mut command, model, &client);
                        let actual_home = command.get_envs().find(|(k, _)| k == &"HOME").unwrap().1;
                        assert_eq!(actual_home, Some(home.as_os_str()));
                        let args: Vec<_> =
                            command.get_args().map(|s| s.to_str().unwrap()).collect();
                        assert_eq!(args[0], "--settings");
                        assert_eq!(&args[2..], ["--model", "nyx-llm-selected"]);
                        assert!(!args[1].contains(&client.key));
                        let settings: serde_json::Value = serde_json::from_str(args[1])?;
                        let chosen =
                            &settings["customModelsConfig"]["customModels"]["nyx-llm-selected"];
                        assert_eq!(chosen["modelName"], format!("gemini-api://models/{model}"));
                        Ok(())
                    })
                })
                .collect();
            for handle in handles {
                handle.join().unwrap()?;
            }
            Ok(())
        })?;
        assert_eq!(std::fs::read(settings)?, br#"{"colorScheme":"dark"}"#);
        Ok(())
    }

    #[test]
    fn codex_config_round_trips_and_preserves_arguments() -> Result<()> {
        let selected = Selection {
            pin_instance: true,
            id: "id".into(),
            name: "test".into(),
            base: "https://nyx.example".into(),
            endpoint: "https://nyx.example/proxy/team".into(),
            model: "model '\"\\\n spaced".into(),
        };
        let mut command = Command::new("mock-codex");
        codex_options(&mut command, &selected, "private-token");
        let args = ["exec", "hello world", "--", "a=b"];
        command.args(args);
        let rendered: Vec<_> = command.get_args().map(|v| v.to_str().unwrap()).collect();
        assert_eq!(&rendered[rendered.len() - args.len()..], &args);
        let mut table = String::new();
        for option in rendered[..rendered.len() - args.len()].chunks_exact(2) {
            assert_eq!(option[0], "-c");
            table.push_str(option[1]);
            table.push('\n');
        }
        let value: toml::Table = toml::from_str(&table)?;
        assert_eq!(value["model"].as_str(), Some(selected.model.as_str()));
        let provider = &value["model_providers"]["nyxid"];
        assert_eq!(provider["query_params"]["_nyxid_via"].as_str(), Some("id"));
        assert_eq!(provider["wire_api"].as_str(), Some("responses"));
        assert_eq!(provider["env_key"].as_str(), Some("NYXID_TOKEN"));
        assert!(!table.contains("private-token"));
        Ok(())
    }
}
