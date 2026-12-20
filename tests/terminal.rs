//! Exercise the shipped binary and terminal inside the disposable acceptance image.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File},
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    process::{Child, Command},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tiny_http::{Response, Server};

const PROVIDER_URL: &str = "https://nyx.example/connect/llm-openai";

struct Fixture {
    home: TempDir,
    server: Arc<Server>,
    worker: Option<thread::JoinHandle<()>>,
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
    keys: Arc<Mutex<Value>>,
}
impl Fixture {
    fn start() -> Result<Self> {
        Self::with_keys(Self::default_keys())
    }
    fn default_keys() -> Value {
        json!(["work", "personal"].map(|id| json!({
            "id":id, "slug":"shared", "name":"My Work", "connected":true,
            "credential_binding":"user", "endpoint_url":if id=="personal" {"https://gateway.example/"} else {"https://gateway.example/v1"}, "proxy_url":"https://canonical.example/proxy/{path}",
            "inference":{"wire_protocol":"openai_responses","model_list":true}
        })))
    }
    fn with_keys(keys: Value) -> Result<Self> {
        Self::with_catalog(keys, |_| (404, json!({})))
    }
    fn with_catalog(
        keys: Value,
        catalog: impl Fn(&str) -> (u16, Value) + Send + 'static,
    ) -> Result<Self> {
        Self::with_server(keys, catalog, &[])
    }
    fn with_server(
        keys: Value,
        catalog: impl Fn(&str) -> (u16, Value) + Send + 'static,
        link_statuses: &'static [&'static str],
    ) -> Result<Self> {
        let home = tempfile::tempdir()?;
        let server = Arc::new(Server::http("127.0.0.1:0").map_err(|e| anyhow::anyhow!("{e}"))?);
        let base = format!("http://{}", server.server_addr());
        let srv = server.clone();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let observed = requests.clone();
        let keys = Arc::new(Mutex::new(keys));
        let current_keys = keys.clone();
        let worker = thread::spawn(move || {
            let mut replies = link_statuses.iter();
            let mut link = 0;
            for mut req in srv.incoming_requests() {
                observed.lock().unwrap().push(req.url().to_owned());
                let auth = req.headers().iter()
                    .find(|h| h.field.equiv("authorization"))
                    .map(|h| h.value.as_str());
                let (status, body) = if auth == Some("Bearer restricted-key") {
                    (403, json!({}))
                } else if auth != Some("Bearer test-token") {
                    (401, json!({}))
                } else {
                    match req.url() {
                        "/api/v1/connect-links" => {
                            let request: Value = serde_json::from_reader(req.as_reader()).unwrap();
                            let slug = request["service_slug"].as_str().unwrap();
                            let version = if slug == "llm-google-ai" {
                                "v1beta"
                            } else {
                                "v1"
                            };
                            if !link_statuses.is_empty() {
                                if req.method() == &tiny_http::Method::Post
                                    && request == json!({"service_slug":"llm-openai"})
                                {
                                    link += 1;
                                    let suffix = if link == 1 { "" } else { "/renewed" };
                                    (200, json!({"connect_url":format!("{PROVIDER_URL}{suffix}"),
                                                 "id":format!("link-{link}")}))
                                } else {
                                    (400, json!({}))
                                }
                            } else if req.method() == &tiny_http::Method::Post
                                && (request.get("endpoint_url").is_none()
                                    || request["endpoint_url"] == format!("https://llm.aelf.dev/{version}"))
                            {
                                (
                                    200,
                                    json!({"connect_url":format!("https://nyx.example/connect/{slug}")}),
                                )
                            } else {
                                (400, json!({}))
                            }
                        }
                        path if path == format!("/api/v1/connect-links/link-{link}")
                            && req.method() == &tiny_http::Method::Get => {
                            let status = replies.next().copied().unwrap_or("pending");
                            let mut body = json!({"id":format!("link-{link}"),"status":status});
                            if status == "completed" {
                                body["connected_service"] = json!({"id":"work"});
                            }
                            (200, body)
                        }
                        "/api/v1/keys" => (200, json!({"keys":current_keys.lock().unwrap().clone()})),
                        url if url.starts_with("/api/v1/llm/models")
                            && req.method() == &tiny_http::Method::Get => catalog(url),
                        "/api/v1/proxy/s/google/models?_nyxid_via=work" => (403, json!({})),
                        "/api/v1/proxy/s/shared/models?_nyxid_via=gateway-73" => {
                            let models: Vec<_> = (0..80).map(|i| format!("team/qjk-{i}")).collect();
                            (200, json!({"data":models}))
                        }
                        "/api/v1/proxy/s/shared/v1/models?_nyxid_via=personal" => {
                            (200, json!({"data":[{"id":"personal-model"}]}))
                        }
                        "/api/v1/proxy/s/shared/models?_nyxid_via=work" => {
                            (200, json!({"data":[{"id":"sample-a"},{"id":"sample-b"}]}))
                        }
                        _ => (404, json!({})),
                    }
                };
                let _ = req.respond(
                    Response::from_string(body.to_string())
                        .with_status_code(status)
                        .with_header(
                            tiny_http::Header::from_bytes("Content-Type", "application/json")
                                .unwrap(),
                        ),
                );
            }
        });
        Ok(Self {
            home,
            server,
            worker: Some(worker),
            base,
            requests,
            keys,
        })
    }
    fn account(&self) -> std::path::PathBuf {
        use sha2::{Digest, Sha256};
        self.home.path().join(".config/nyx-llm-cli/rust-v1/nyxid/accounts")
            .join(format!("{:x}", Sha256::digest(self.base.as_bytes())))
    }
    fn signed_in_account(&self) -> Result<std::path::PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        let account = self.account();
        let profile = account.join(".nyxid/profiles/nyx-llm");
        fs::create_dir_all(&profile)?;
        fs::write(profile.join("auth_kind"), "agent_key")?;
        fs::write(profile.join("base_url"), &self.base)?;
        fs::write(profile.join("token"), "test-token")?;
        fs::set_permissions(profile.join("token"), fs::Permissions::from_mode(0o600))?;
        Ok(account)
    }
    fn command(&self) -> Command {
        let mut cmd = Command::new(
            env::var_os("NYX_ACCEPTANCE_BIN")
                .unwrap_or_else(|| env!("CARGO_BIN_EXE_nyx-llm").into()),
        );
        cmd.env_clear()
            .env("HOME", self.home.path())
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("TERM", "xterm-256color")
            .env("LANG", "C.UTF-8")
            .env("NYXID_TOKEN", "test-token")
            .env("NYXID_BASE_URL", &self.base);
        for (key, value) in [
            ("CODEX_HOME", ".codex"),
            ("CLAUDE_CONFIG_DIR", ".claude"),
            ("AGY_CONFIG_DIR", ".gemini/antigravity-cli"),
        ] {
            cmd.env(key, self.home.path().join(value));
        }
        cmd
    }
    fn call(&self, args: &[&str]) -> Result<String> {
        let r = self.command().args(args).output()?;
        ensure!(
            r.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&r.stderr)
        );
        Ok(String::from_utf8(r.stdout)?)
    }
    fn set_keys(&self, keys: Value) {
        *self.keys.lock().unwrap() = keys;
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.unblock();
        self.worker.take().unwrap().join().unwrap();
    }
}

#[test]
fn cli_keeps_existing_production_files_and_restores_selection() -> Result<()> {
    let f = Fixture::start()?;
    let markers = [
        ".local/bin/codex",
        ".local/bin/nyxid",
        ".local/bin/claude",
        ".local/bin/agy",
        ".codex/config.toml",
        ".codex/auth.json",
        ".claude/settings.json",
        ".gemini/antigravity-cli/settings.json",
        ".nyxid/access_token",
        ".zshrc",
        ".bashrc",
    ];
    for marker in markers {
        let p = f.home.path().join(marker);
        fs::create_dir_all(p.parent().unwrap())?;
        fs::write(p, marker)?;
    }
    assert!(f.call(&[])?.contains("Manage CLI installations, configuration profiles and NyxID connections"));
    assert!(f.call(&["services", "codex"])?.contains("work"));
    assert!(
        f.call(&["models", "codex", "--service", "work"])?
            .contains("sample-b")
    );
    assert_eq!(
        f.call(&["models", "claude", "--service", "personal"])?
            .trim(),
        "personal-model"
    );
    f.call(&[
        "configure",
        "claude",
        "--service",
        "personal",
        "--model",
        "personal-model",
    ])?;
    for model in ["sample-a", "sample-a", "sample-b"] {
        f.call(&["configure", "codex", "--service", "work", "--model", model, "--yes"])?;
    }
    let h: Vec<Value> = serde_json::from_str(&f.call(&["history", "codex", "--json"])?)?;
    assert_eq!(h.len(), 1);
    let snapshot = h[0]["snapshot_id"].as_str().unwrap();
    assert!(f.call(&["history", "codex"])?.contains(snapshot));
    let attempt = f.command().args(["restore", "codex", snapshot]).output()?;
    assert!(!attempt.status.success());
    assert!(f.call(&["status"])?.contains("sample-b"));
    f.call(&["restore", "codex", snapshot, "--yes"])?;
    assert!(f.call(&["status"])?.contains("sample-a"));
    let bad = f
        .command()
        .args([
            "configure",
            "codex",
            "--service",
            "missing",
            "--model",
            "bad",
        ])
        .output()?;
    assert_eq!(bad.status.code(), Some(1));
    assert!(String::from_utf8(bad.stderr)?.contains("Connection unavailable"));
    assert!(f.call(&["status"])?.contains("sample-a"));
    for marker in markers {
        assert_eq!(fs::read(f.home.path().join(marker))?, marker.as_bytes());
    }
    Ok(())
}

#[test]
fn cli_guides_empty_recommendations_and_keeps_all_connections_pipeable() -> Result<()> {
    let f = Fixture::start()?;
    let empty = f.command().args(["services", "claude"]).output()?;
    assert!(empty.status.success() && empty.stdout.is_empty());
    let hint = String::from_utf8(empty.stderr)?;
    assert!(hint.contains("nyx-llm services claude --all"), "{hint:?}");
    let all = f.command().args(["services", "claude", "--all"]).output()?;
    assert!(all.status.success());
    assert_eq!(
        String::from_utf8(all.stdout)?,
        format!(
            "work\tMy Work\t{0}/api/v1/proxy/s/shared\npersonal\tMy Work\t{0}/api/v1/proxy/s/shared/v1\n",
            f.base
        )
    );
    assert!(String::from_utf8(all.stderr)?.contains("not guaranteed"));
    Ok(())
}

#[test]
fn cli_suggests_adding_a_provider_when_even_all_is_empty() -> Result<()> {
    let f = Fixture::with_keys(json!([]))?;
    let out = f.command().args(["services", "codex", "--all"]).output()?;
    assert!(out.status.success() && out.stdout.is_empty());
    let hint = String::from_utf8(out.stderr)?;
    assert!(hint.contains("nyx-llm connect codex"), "{hint:?}");
    Ok(())
}

#[test]
fn cli_offers_manual_configuration_without_printing_a_fake_model() -> Result<()> {
    let f = Fixture::with_keys(json!([{
        "id":"manual", "slug":"shared", "connected":true, "credential_binding":"user"
    }]))?;
    let out = f
        .command()
        .args(["models", "claude", "--service", "manual"])
        .output()?;
    assert!(out.status.success() && out.stdout.is_empty());
    let hint = String::from_utf8(out.stderr)?;
    assert!(
        hint.contains("nyx-llm configure claude --service")
            && hint.contains("manual")
            && hint.contains("--model"),
        "{hint:?}"
    );
    Ok(())
}

fn google_keys() -> Value {
    json!(["work", "personal"].map(|id| json!({
        "id":id, "slug":"google", "name":"Google", "catalog_service_slug":"llm-google-ai",
        "connected":true, "credential_binding":"user"
    })))
}

fn catalog_page(url: &str) -> (u16, Value) {
    let model = json!({
        "id":"nyxid/gemini-4-hydrogen", "availability":"request_dependent",
        "capabilities":{"protocols":["openai_chat"], "tools":true,
            "input_modalities":["text"], "output_modalities":["text"]}
    });
    match url {
        "/api/v1/llm/models" => {
            let mut unavailable = model.clone();
            unavailable["id"] = json!("nyxid/unavailable");
            unavailable["availability"] = json!("unavailable");
            let mut wrong_protocol = model.clone();
            wrong_protocol["id"] = json!("nyxid/wrong-protocol");
            wrong_protocol["capabilities"]["protocols"] = json!(["openai_responses"]);
            let mut no_tools = model;
            no_tools["id"] = json!("nyxid/no-tools");
            no_tools["capabilities"]["tools"] = json!(false);
            (200, json!({"models":[unavailable, wrong_protocol, no_tools],"next_after":"nyxid/cursor"}))
        }
        "/api/v1/llm/models?after=nyxid%2Fcursor" => {
            (200, json!({"models":[model,model],"next_after":null}))
        }
        _ => (400, json!({})),
    }
}

#[test]
fn agy_appends_platform_without_querying_it_on_personal_failures() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let f = Fixture::with_catalog(google_keys(), move |url| {
        counter.fetch_add(1, Ordering::Relaxed);
        catalog_page(url)
    })?;
    for tool in ["codex", "claude"] {
        assert!(!f.call(&["services", tool, "--all"])?.contains("nyxid-platform"));
        let out = f.command().args(["models", tool, "--service", "nyxid-platform"]).output()?;
        assert!(!out.status.success());
    }
    f.call(&["configure", "agy", "--service", "work", "--model", "own-model"])?;
    let denied = f.command().args(["models", "agy", "--service", "work"]).output()?;
    assert!(!denied.status.success() && String::from_utf8(denied.stderr)?.contains("403"));
    assert!(f.call(&["status"])?.contains("own-model"));
    let services = f.call(&["services", "agy"])?;
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let ids: Vec<_> = services.lines().map(|line| line.split('\t').next().unwrap()).collect();
    assert_eq!(ids, ["work", "personal", "nyxid-platform"]);
    assert!(services.contains("billed separately"));
    assert!(services.ends_with(&format!("{}/api/v1/llm/gateway/v1/chat/completions\n", f.base)));
    Ok(())
}

#[test]
fn platform_selection_requires_an_eligible_full_id_and_saves_the_gateway() -> Result<()> {
    let f = Fixture::with_catalog(google_keys(), catalog_page)?;
    let listing = f.command().args(["models", "agy", "--service", "nyxid-platform"]).output()?;
    assert!(listing.status.success(), "{listing:?}");
    assert_eq!(String::from_utf8(listing.stdout)?, "nyxid/gemini-4-hydrogen\n");
    assert!(String::from_utf8(listing.stderr)?.contains("billed separately"));
    for model in ["gemini-4-hydrogen", "nyxid/unlisted", "nyxid/no-tools"] {
        let out = f.command().args([
            "configure", "agy", "--service", "nyxid-platform", "--model", model, "--yes",
        ]).output()?;
        assert!(!out.status.success());
    }
    assert!(!f.call(&["status"])?.contains("nyxid-platform"));
    f.call(&["configure", "agy", "--service", "nyxid-platform", "--model", "nyxid/gemini-4-hydrogen"])?;
    f.call(&["configure", "agy", "--service", "work", "--model", "own", "--yes"])?;
    let history: Value = serde_json::from_str(&f.call(&["history", "agy", "--json"])?)?;
    let saved = &history[0]["selection"];
    assert_eq!(saved["id"], "nyxid-platform");
    assert_eq!(saved["pin_instance"], false);
    assert_eq!(saved["endpoint"], format!("{}/api/v1/llm/gateway/v1/chat/completions", f.base));
    assert_eq!(saved["model"], "nyxid/gemini-4-hydrogen");
    Ok(())
}

#[test]
fn platform_rejects_repeated_catalog_cursors_and_empty_lists_cannot_be_bypassed() -> Result<()> {
    for next in [json!("repeat"), Value::Null] {
        let repeats = !next.is_null();
        let f = Fixture::with_catalog(json!([]), move |_| {
            (200, json!({"models":[],"next_after":next}))
        })?;
        let out = f.command().args(["models", "agy", "--service", "nyxid-platform"]).output()?;
        assert_eq!(out.status.success(), !repeats);
        assert!(out.stdout.is_empty());
        let hint = String::from_utf8(out.stderr)?;
        assert!(hint.contains(if repeats { "cursor" } else { "No eligible" }), "{hint}");
        assert!(!hint.contains("--model"));
    }
    Ok(())
}

#[test]
fn keyboard_explicitly_selects_the_separately_billed_platform() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let f = Fixture::with_catalog(google_keys(), move |url| {
        counter.fetch_add(1, Ordering::Relaxed);
        catalog_page(url)
    })?;
    let mut p = Pty::tui(f.command())?;
    p.expect("NyxID")?;
    p.send(b"jjj\rj\r")?;
    p.expect("nyxid-platform")?;
    p.send(b"jj")?;
    p.expect("billed separately")?;
    p.send(b"\r")?;
    p.expect("hydrogen")?;
    p.send(b"\r")?;
    p.expect("Applied model")?;
    p.send(b"q")?;
    assert!(p.child.wait()?.success());
    assert!(f.call(&["status"])?.contains("nyxid/gemini-4-hydrogen"));
    assert_eq!(calls.load(Ordering::Relaxed), 2, "one GET per catalog page");
    Ok(())
}

// Drive a real terminal with a bounded blocking read for each expected screen.
// Crossterm positions the cursor between wide glyphs even within a single label.
fn printable_text(bytes: &[u8]) -> String {
    let mut visible = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"\x1b[") {
            i += 2;
            while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
        } else {
            visible.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&visible).into_owned()
}

struct Pty {
    master: File,
    slave: Option<File>,
    child: Child,
}
impl Pty {
    fn tui(mut cmd: Command) -> Result<Self> {
        cmd.arg("tui");
        Self::start(cmd)
    }

    fn pair() -> Result<(File, File)> {
        let (mut master, mut slave) = (-1, -1);
        let size = libc::winsize {
            ws_row: 30,
            ws_col: 110,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // openpty returns two distinct owned descriptors.
        ensure!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    &size,
                )
            } == 0,
            "openpty failed"
        );
        let master = unsafe { File::from_raw_fd(master) };
        let slave = unsafe { File::from_raw_fd(slave) };
        // A sibling test must not keep this terminal open after the client exits.
        for file in [&master, &slave] {
            ensure!(
                unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == 0,
                "fcntl failed"
            );
        }
        Ok((master, slave))
    }
    fn start(mut cmd: Command) -> Result<Self> {
        let (master, slave) = Self::pair()?;
        cmd.stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave.try_clone()?);
        let child = cmd.spawn()?;
        Ok(Self {
            master,
            slave: Some(slave),
            child,
        })
    }
    // Keep stdout pipeable while stdin and stderr use the same terminal.
    fn cli(mut cmd: Command, args: &[&str], exit: i32) -> Result<(String, String)> {
        let (mut master, slave) = Self::pair()?;
        let child = cmd.args(args)
            .stdin(slave.try_clone()?)
            .stderr(slave)
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        drop(cmd);
        let mut errors = Vec::new();
        // Linux reports EIO when the last slave closes. Other systems return EOF.
        if let Err(err) = master.read_to_end(&mut errors)
            && err.raw_os_error() != Some(libc::EIO)
        {
            return Err(err.into());
        }
        let output = child.wait_with_output()?;
        let stdout = String::from_utf8(output.stdout)?;
        let stderr = String::from_utf8(errors)?.replace("\r\n", "\n");
        assert_eq!(output.status.code(), Some(exit), "{args:?} {stdout} {stderr}");
        Ok((stdout, stderr))
    }
    fn expect(&mut self, text: &str) -> Result<()> {
        self.read_until(Some(text), 10)?;
        Ok(())
    }
    fn finish(mut self, exit: i32, seconds: u64) -> Result<String> {
        drop(self.slave.take());
        let output = self.read_until(None, seconds)?;
        assert_eq!(self.child.wait()?.code(), Some(exit), "{output}");
        Ok(output)
    }
    fn read_until(&mut self, text: Option<&str>, seconds: u64) -> Result<String> {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        let mut bytes = Vec::new();
        loop {
            if let Some(text) = text
                && (bytes.windows(text.len()).any(|w| w == text.as_bytes())
                    || printable_text(&bytes).contains(text))
            {
                return Ok(printable_text(&bytes));
            }
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as i32;
            let mut p = libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            ensure!(
                remaining > 0 && unsafe { libc::poll(&mut p, 1, remaining) } > 0,
                "未看到 {text:?}，终端输出 {}",
                String::from_utf8_lossy(&bytes)
            );
            let mut buf = [0u8; 8192];
            let n = match self.master.read(&mut buf) {
                Err(err) if err.raw_os_error() == Some(libc::EIO) => 0,
                result => result?,
            };
            if n == 0 {
                ensure!(text.is_none(), "终端已关闭，未看到 {text:?}，输出 {}", printable_text(&bytes));
                return Ok(printable_text(&bytes));
            }
            bytes.extend_from_slice(&buf[..n]);
        }
    }
    fn send(&mut self, input: &[u8]) -> Result<()> {
        self.master.write_all(input)?;
        self.master.flush()?;
        Ok(())
    }
}
impl Drop for Pty {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn switching_same_name_and_model_still_identifies_the_active_instance() -> Result<()> {
    let f = Fixture::start()?;
    for id in ["work", "personal"] {
        f.call(&["configure", "codex", "--service", id, "--model", "shared", "--yes"])?;
        let status = f.call(&["status"])?;
        assert!(status.contains(&f.base), "{status}");
        assert!(status.contains(&format!("My Work ({id})")), "{status}");
    }
    let history = f.call(&["history", "codex"])?;
    let snapshot = history.split('\t').next().unwrap();
    f.call(&["restore", "codex", snapshot, "--yes"])?;
    let status = f.call(&["status"])?;
    assert!(status.contains("My Work (work)") && !status.contains("My Work (personal)"));
    Ok(())
}

#[test]
fn deployments_keep_independent_current_models_and_restore_targets() -> Result<()> {
    let a = Fixture::start()?;
    let b = Fixture::start()?;
    let on_b = |args: &[&str]| -> Result<String> {
        let out = a.command().env("NYXID_BASE_URL", &b.base).args(args).output()?;
        ensure!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        Ok(String::from_utf8(out.stdout)?)
    };
    for model in ["a-first", "a-latest"] {
        a.call(&["configure", "codex", "--service", "work", "--model", model, "--yes"])?;
    }
    let history = a.call(&["history", "codex", "--json"])?;
    let entries: Vec<Value> = serde_json::from_str(&history)?;
    let first = entries[0]["snapshot_id"].as_str().unwrap();
    assert!(!on_b(&["status"])?.contains("a-latest"));
    assert_eq!(on_b(&["history", "codex", "--json"])?.trim(), "[]");
    on_b(&["configure", "codex", "--service", "work", "--model", "b-only"])?;
    let rejected = a.command().env("NYXID_BASE_URL", &b.base)
        .args(["restore", "codex", first, "--yes"]).output()?;
    assert!(!rejected.status.success());
    assert!(a.call(&["status"])?.contains("a-latest"));
    assert_eq!(a.call(&["history", "codex", "--json"])?, history);
    a.call(&["restore", "codex", first, "--yes"])?;
    assert!(a.call(&["status"])?.contains("a-first"));
    assert!(on_b(&["status"])?.contains("b-only"));
    assert_eq!(on_b(&["history", "codex", "--json"])?.trim(), "[]");
    Ok(())
}

#[test]
fn saved_profiles_remain_listable_when_the_current_settings_link_is_broken() -> Result<()> {
    let f = Fixture::start()?;
    let home = f.home.path();
    fs::write(home.join("saved.toml"), "model = 'saved'")?;
    f.call(&["profile", "import", "codex", home.join("saved.toml").to_str().unwrap()])?;
    fs::create_dir(home.join(".codex"))?;
    std::os::unix::fs::symlink("missing", home.join(".codex/config.toml"))?;
    let out = f.command().args(["profile", "list", "codex"]).output()?;
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout)?.trim(), "saved");
    assert!(String::from_utf8(out.stderr)?.contains("Could not back up"));
    Ok(())
}

#[test]
fn guided_setup_signs_in_selects_a_model_browses_and_returns_to_clone() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::start()?;
    let root = fixture.home.path();
    let projects = root.join("projects");
    fs::create_dir(&projects)?;
    fs::create_dir(projects.join("local work"))?;
    fs::write(root.join("nyxid"), format!(r#"#!/bin/sh
set -eu
case "$2" in
  resume)
    test "$3" = original
    umask 077
    p="$HOME/.nyxid/profiles/nyx-llm"
    mkdir -p "$p"
    echo agent_key > "$p/auth_kind"
    echo {} > "$p/base_url"
    echo test-token > "$p/token"
    echo '{{"status":"authenticated","auth":{{"auth_kind":"agent_key"}},"profile":"nyx-llm"}}'
    ;;
  *)
    echo '{{"verification_uri":"https://example.test/approve","user_code":"ABCD-1234","request_id":"original"}}'
    ;;
esac
"#, fixture.base))?;
    fs::write(root.join("codex"), "#!/bin/sh\necho \"client in $PWD\"\n")?;
    fs::write(root.join("git"), "#!/bin/sh\ntest \"$3\" = https://host/org/new.git\n")?;
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    fs::write(root.join(opener), r#"#!/bin/sh
echo "$1" >> "$HOME/links"
test ! -f "$HOME/opened" || exit 1
: > "$HOME/opened"
"#)?;
    for tool in ["nyxid", "git", "codex", opener] {
        fs::set_permissions(root.join(tool), fs::Permissions::from_mode(0o700))?;
    }
    let guided = || -> Result<Pty> {
        let mut command = fixture.command();
        command.env_remove("NYXID_TOKEN")
            .current_dir(&projects).env("PATH", format!("{}:/usr/bin:/bin", root.display()));
        let mut p = Pty::tui(command)?;
        p.expect("Guided")?;
        p.send(b"\x1b[F\r")?;
        Ok(p)
    };
    let mut p = guided()?;
    p.expect("https://example.test/approve")?;
    p.send(b"\x1b[<0;2;3M\x1b[<0;2;3m")?;
    p.expect("access")?;
    p.send(b"o")?;
    p.expect("manually")?;
    assert_eq!(fs::read_to_string(root.join("links"))?, "https://example.test/approve\n".repeat(2));
    p.send(b"\r")?;
    p.expect("Antigravity")?;
    p.send(b"\r")?;
    p.expect("personal")?;
    p.send(b"\r")?;
    p.expect("sample-a")?;
    p.send(b"\r")?;
    p.expect("Clone")?;
    p.send(b"jjj\r\r")?;
    p.expect(&format!("client in {}/local work", projects.display()))?;
    p.send(b"q")?;
    assert!(p.child.wait()?.success());

    let mut p = guided()?;
    p.expect("Antigravity")?;
    p.send(b"\r")?;
    p.expect("sample-a")?;
    p.send(b"\rj\r")?;
    p.expect("HTTPS")?;
    p.send(b"\x1b[200~https://host/org/new.git\x1b[201~\r")?;
    p.expect("Ctrl-U")?;
    p.send(b"\r")?;
    p.expect(&format!("client in {}/new", projects.display()))?;
    p.send(b"q")?;
    assert!(p.child.wait()?.success());
    Ok(())
}

#[test]
fn automatic_start_uses_the_saved_model_and_current_directory_for_both_entry_points() -> Result<()> {
    let f = Fixture::with_login("test-token")?;
    f.signed_in_account()?;
    f.call(SELECT_MODEL)?;
    let project = f.home.path().join("my project");
    fs::create_dir(&project)?;
    for args in [&[][..], &["start"][..]] {
        let mut cmd = f.managed_command();
        cmd.args(args).current_dir(&project);
        let output = Pty::start(cmd)?.finish(17, 10)?;
        assert_eq!(output.matches("client output").count(), 1, "{output}");
    }
    let cwd = project.canonicalize()?;
    assert_eq!(fs::read_to_string(f.home.path().join("events"))?,
        format!("client {}\n", cwd.display()).repeat(2));
    f.check_codex("work", "sample-a", 2)?;
    assert_eq!(f.call(&["history", "codex", "--json"])?.trim(), "[]");
    Ok(())
}

fn provider_wait(statuses: &'static [&'static str]) -> Result<(Fixture, Pty)> {
    let f = Fixture::with_server(json!([]), |_| (404, json!({})), statuses)?;
    f.mock_login("test-token", &[])?;
    f.signed_in_account()?;
    let mut cmd = f.managed_command();
    cmd.arg("start");
    let mut p = Pty::start(cmd)?;
    p.expect(PROVIDER_URL)?;
    Ok((f, p))
}

#[test]
fn automatic_start_refreshes_connection_without_id_and_launches_after_keys_change() -> Result<()> {
    let (f, p) = provider_wait(&[])?;
    f.set_keys(Fixture::default_keys());
    p.finish(17, 9)?;
    f.check_codex("personal", "personal-model", 1)?;
    let requests = f.requests.lock().unwrap();
    assert_eq!(requests.iter().filter(|s| s.starts_with("/api/v1/connect-links")).count(), 1);
    assert!(requests.iter().skip_while(|s| *s != "/api/v1/connect-links").any(|s| s == "/api/v1/keys"));
    Ok(())
}

#[test]
fn automatic_start_renews_expired_connection_link_and_uses_completed_status() -> Result<()> {
    let started = Instant::now();
    let (f, p) = provider_wait(&["pending", "expired", "completed"])?;
    f.set_keys(Fixture::default_keys());
    let output = p.finish(17, 16)?;
    assert!(started.elapsed() >= Duration::from_secs(9));
    assert!(output.contains("renewed"), "{output}");
    f.check_codex("work", "sample-a", 1)?;
    let events = fs::read_to_string(f.home.path().join("events"))?;
    assert_eq!(events.lines().filter(|s| s.starts_with("open ")).collect::<Vec<_>>(),
        [format!("open {PROVIDER_URL}"), format!("open {PROVIDER_URL}/renewed")]);
    let requests = f.requests.lock().unwrap();
    assert_eq!(requests.iter().filter(|s| s.starts_with("/api/v1/connect-links"))
        .map(String::as_str).collect::<Vec<_>>(), [
        "/api/v1/connect-links", "/api/v1/connect-links/link-1", "/api/v1/connect-links/link-1",
        "/api/v1/connect-links", "/api/v1/connect-links/link-2",
    ]);
    Ok(())
}

#[test]
fn automatic_start_stops_when_the_connection_is_cancelled() -> Result<()> {
    for browser in [false, true] {
        let (f, mut p) = provider_wait(&["cancelled"])?;
        if browser {
            assert!(p.finish(1, 8)?.contains("cancelled"));
        } else {
            p.send(b"\x1b")?;
            p.finish(0, 2)?;
        }
        assert_eq!(fs::read_to_string(f.home.path().join("events"))?, format!("open {PROVIDER_URL}\n"));
        let requests = f.requests.lock().unwrap();
        assert_eq!(requests.iter().filter(|s| s.starts_with("/api/v1/connect-links")).count(),
            if browser { 2 } else { 1 });
    }
    Ok(())
}

#[test]
#[ignore = "Local latency measurement with the release binary"]
fn project_startup_latency() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::start()?;
    let root = f.home.path();
    fs::write(root.join("codex"), "#!/bin/sh\necho started\n")?;
    fs::set_permissions(root.join("codex"), fs::Permissions::from_mode(0o700))?;
    f.call(&["configure", "codex", "--service", "work", "--model", "sample-a"])?;
    for mode in ["start", "open"] {
        let mut timings = Vec::new();
        for _ in 0..20 {
            let mut command = f.command();
            command.current_dir(root).env("PATH", root).arg(mode);
            let now = Instant::now();
            if mode == "start" {
                let mut p = Pty::start(command)?;
                p.expect("started")?;
                timings.push(now.elapsed().as_micros());
                assert!(p.child.wait()?.success());
            } else {
                let output = command.args(["codex", "."]).output()?;
                timings.push(now.elapsed().as_micros());
                assert_eq!(output.stdout, b"started\n");
                assert!(output.status.success());
            }
        }
        timings.sort_unstable();
        eprintln!("{mode} n=20 p50={} us p95={} us", timings[9], timings[18]);
    }
    Ok(())
}

#[test]
fn open_project_uses_git_credentials_and_preserves_client_arguments() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::start()?;
    f.call(&["configure", "codex", "--service", "work", "--model", "sample-a"])?;
    let root = f.home.path();
    fs::write(root.join("codex"), r#"#!/bin/sh
echo "vendor:$PWD"
for arg do printf '<%s>\n' "$arg"; done
exit 17
"#)?;
    fs::write(root.join("git"), r#"#!/bin/sh
set -eu
test "$#" = 4
test "$1" = clone
test "$2" = --
test "$4" = .
test "$HOME" = "$PATH"
test "$GIT_CONFIG_GLOBAL" = "$HOME/.gitconfig"
test "$SSH_AUTH_SOCK" = "$HOME/ssh-agent"
test -z "${NYXID_TOKEN+x}"
test "$GIT_ALLOW_PROTOCOL" = https:ssh
test "$3" = git@host:org/repo.git || exit 128
printf '%s' "$3" > cloned
"#)?;
    for tool in ["codex", "git"] {
        fs::set_permissions(root.join(tool), fs::Permissions::from_mode(0o700))?;
    }
    let run = |args: &[&str]| {
        f.command().current_dir(root)
            .env("PATH", root)
            .env("GIT_CONFIG_GLOBAL", root.join(".gitconfig"))
            .env("SSH_AUTH_SOCK", root.join("ssh-agent"))
            .args(["open", "codex", "my project"]).args(args).output()
    };
    for url in ["https://host/org/denied", "--config", "ext::evil"] {
        let output = run(&["--clone", url])?;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!root.join("my project").exists());
    }
    let url = "git@host:org/repo.git";
    let output = run(&["--clone", url, "--", "--dir", "two words"])?;
    assert_eq!(output.status.code(), Some(17), "{output:?}");
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains(&format!("vendor:{}/my project", root.display())));
    assert!(stdout.contains("<--dir>\n<two words>"));
    let existing = run(&["--clone", url])?;
    assert_eq!(existing.status.code(), Some(1));
    assert!(existing.stdout.is_empty());
    assert_eq!(fs::read_to_string(root.join("my project/cloned"))?, url);
    assert_eq!(run(&[])?.status.code(), Some(17));
    Ok(())
}

#[test]
fn launch_rechecks_the_selection_shown_in_the_terminal() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::start()?;
    let mock = f.home.path().join("codex");
    fs::write(&mock, "#!/bin/sh\necho vendor-started\n")?;
    fs::set_permissions(&mock, fs::Permissions::from_mode(0o700))?;
    f.call(&["configure", "codex", "--service", "work", "--model", "sample-a"])?;
    let mut command = f.command();
    command.env("PATH", f.home.path());
    let mut tui = Pty::tui(command)?;
    tui.expect("NyxID")?;
    tui.send(b"\x1b[B\r")?;
    tui.expect("sample-a")?;
    f.call(&["configure", "codex", "--service", "work", "--model", "sample-b", "--yes"])?;
    tui.send(b"\r")?;
    tui.expect("Selection changed")?;
    tui.send(b"\r")?;
    tui.expect("exited with status 0")?;
    tui.send(b"q")?;
    assert!(tui.child.wait()?.success());
    Ok(())
}

#[test]
fn keyboard_filters_other_connections_and_models_by_id() -> Result<()> {
    let keys: Vec<_> = (0..80)
        .map(|i| json!({
            "id":format!("gateway-{i}"), "name":"Shared", "slug":"shared", "connected":true,
            "credential_binding":"user", "inference":{"wire_protocol":"openai_responses","model_list":true}
        }))
        .collect();
    let f = Fixture::with_keys(Value::Array(keys))?;
    let mut p = Pty::tui(f.command())?;
    p.expect("NyxID")?;
    p.send(b"jj\rj\r")?;
    p.expect("No recommended")?;
    p.send(b"\r")?;
    p.expect("guaranteed")?;
    p.send(b"/\x1b[200~GATEWAY-73\x1b[201~\r")?;
    p.expect("qjk-0")?;
    p.send(b"\x1b")?;
    p.expect("gateway-73")?;
    // The first two matches are 6 and 60. Down must move within the filtered list.
    p.send(b"\r/team/qjk-6\x1b[B\r")?;
    p.expect("Applied model")?;
    p.send(b"q")?;
    assert!(p.child.wait()?.success());
    assert!(f.call(&["status"])?.contains("team/qjk-60"));
    Ok(())
}

#[test]
fn keyboard_can_clear_a_filter_or_enter_an_unlisted_model() -> Result<()> {
    let f = Fixture::start()?;
    let mut p = Pty::tui(f.command())?;
    p.expect("NyxID")?;
    p.send(b"j\rj\r\r")?;
    p.expect("sample-a")?;
    p.send(b"/missing")?;
    p.expect("No matches")?;
    p.send(b"\x1b")?;
    p.expect("sample-a")?;
    p.send(b"/missing\r")?;
    p.expect("Input")?;
    p.send(b"custom-id\r")?;
    p.expect("Applied model")?;
    p.send(b"q")?;
    assert!(p.child.wait()?.success());
    assert!(f.call(&["status"])?.contains("custom-id"));
    Ok(())
}

#[test]
fn keyboard_selects_model_and_restores_terminal() -> Result<()> {
    let f = Fixture::start()?;
    let mut p = Pty::tui(f.command())?;
    p.expect("NyxID")?;
    p.send(b"\x1b[B\r")?;
    p.expect("Install Codex")?;
    p.send(b"\x1b[B\r")?;
    p.expect("My Work")?;
    p.send(b"\r")?;
    p.expect("sample-a")?;
    p.send(b"\r")?;
    p.expect("Applied model")?;
    p.send(b"q")?;
    p.expect("\x1b[?1049l")?;
    ensure!(p.child.wait()?.success(), "TUI 退出失败");
    let mut mode = std::mem::MaybeUninit::uninit();
    ensure!(
        unsafe { libc::tcgetattr(p.slave.as_ref().unwrap().as_raw_fd(), mode.as_mut_ptr()) } == 0,
        "无法读取终端状态"
    );
    let flags = unsafe { mode.assume_init() }.c_lflag;
    assert_eq!(
        flags & (libc::ICANON | libc::ECHO),
        libc::ICANON | libc::ECHO
    );
    assert!(f.call(&["status"])?.contains("sample-a"));
    Ok(())
}

#[test]
fn choosing_provider_opens_one_prefilled_form_and_resumes_after_host_handoff() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::start()?;
    for (tool, slug) in [
        ("codex", "llm-openai"),
        ("claude", "llm-anthropic"),
        ("agy", "llm-google-ai"),
    ] {
        assert_eq!(
            fixture
                .call(&["connect", tool, "--upstream", "aelf"])?
                .trim(),
            format!("https://nyx.example/connect/{slug}")
        );
        assert_eq!(fixture.call(&["connect", tool])?.trim(), format!("https://nyx.example/connect/{slug}"));
    }
    let root = fixture.home.path();
    let opener = root.join(if cfg!(target_os = "macos") { "open" } else { "xdg-open" });
    fs::write(&opener, r#"#!/bin/sh
printf '%s\n' "$1" >> "$HOME/links"
test ! -f "$HOME/fail-open"
"#)?;
    fs::set_permissions(&opener, fs::Permissions::from_mode(0o700))?;
    fs::write(root.join("fail-open"), "")?;
    let link = "https://nyx.example/connect/llm-openai\n";
    let creations = || fixture.requests.lock().unwrap().iter()
        .filter(|path| path.as_str() == "/api/v1/connect-links").count();
    let before = creations();
    let mut command = fixture.command();
    command.env("PATH", root);
    let mut terminal = Pty::tui(command)?;
    terminal.expect("NyxID")?;
    terminal.send(b"\x1b[B\r")?;
    terminal.expect("Install Codex")?;
    terminal.send(b"\x1b[B\r")?;
    terminal.expect("My Work")?;
    terminal.send(b"\x1b[F\r")?;
    terminal.expect("llm.aelf.dev")?;
    terminal.send(b"\r")?;
    terminal.expect("Could not open the browser")?;
    assert_eq!(fs::read_to_string(root.join("links"))?, link);
    assert_eq!(creations(), before + 1);
    fs::remove_file(root.join("fail-open"))?;
    terminal.send(b"\r")?;
    terminal.expect("My Work")?;
    // Try the alternate list, then the official endpoint in the provider picker.
    terminal.send(b"\x1b[F\x1b[A\r")?;
    terminal.expect("My Work")?;
    terminal.send(b"\x1b[F\r\x1b[F\r")?;
    terminal.expect("Requested")?;
    assert_eq!(fs::read_to_string(root.join("links"))?, link.repeat(2));
    assert_eq!(creations(), before + 2);
    terminal.send(b"\x1b[B\rq")?;
    terminal.expect("\x1b[?1049l")?;
    assert!(terminal.child.wait()?.success());
    assert_eq!(fs::read_to_string(root.join("links"))?, link.repeat(3));
    assert_eq!(creations(), before + 2);
    Ok(())
}

#[test]
fn inherited_path_selects_the_first_executable_and_ignores_legacy_copies() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let f = Fixture::start()?;
    let root = f.home.path();
    for directory in ["invalid", "first", "second"] {
        fs::create_dir(root.join(directory))?;
    }
    fn executable(path: &std::path::Path) -> Result<()> {
        fs::write(path, "#!/bin/sh\n: > should-not-run\n")?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        Ok(())
    }
    executable(&root.join("second/codex"))?;
    symlink("../second/codex", root.join("first/codex"))?;
    fs::write(root.join("invalid/codex"), "non-executable")?;
    fs::create_dir(root.join("first/agy"))?;
    symlink("missing", root.join("first/claude"))?;
    executable(&root.join("nyxid"))?;
    let managed = root.join(".config/nyx-llm-cli/rust-v1/codex/versions");
    fs::create_dir_all(managed.join("release-test/bin"))?;
    executable(&managed.join("release-test/bin/codex"))?;
    symlink("release-test", managed.join("active"))?;
    let command = |path: &str| {
        let mut cmd = f.command();
        cmd.current_dir(root).env("PATH", path);
        cmd
    };
    let output = command("invalid:first::second").arg("status").output()?;
    assert!(output.status.success());
    let status = String::from_utf8(output.stdout)?;
    assert!(
        status.contains(root.join("first/codex").to_str().unwrap()),
        "{status}"
    );
    assert!(!status.contains(managed.join("release-test/bin/codex").to_str().unwrap()));
    assert!(status.contains(root.join("nyxid").to_str().unwrap()));
    assert!(
        !status.contains("second/codex")
            && !status.contains("first/agy")
            && !status.contains("first/claude")
    );
    let swapped = command("second:first").arg("status").output()?;
    let swapped = String::from_utf8(swapped.stdout)?;
    assert!(swapped.contains(root.join("second/codex").to_str().unwrap()));
    assert!(!swapped.contains("first/codex"));
    let mut tui = Pty::tui(command("first"))?;
    assert!(status.contains("Codex  Installed"));
    tui.expect("NyxID")?;
    tui.send(b"\x1b[B\r")?;
    tui.expect("first/codex")?;
    tui.send(b"q")?;
    tui.expect("\x1b[?1049l")?;
    assert!(tui.child.wait()?.success());
    assert!(!root.join("should-not-run").exists());
    Ok(())
}

#[test]
fn saved_native_profile_runs_with_the_path_executable_without_changing_global_settings() -> Result<()> {
    use std::os::unix::fs::symlink;
    const CASE: &str = "saved_native_profile_runs_with_the_path_executable_without_changing_global_settings";
    if let Some(expected) = env::var_os("NYX_TEST_SESSION_CONTENT") {
        let desktop = std::path::PathBuf::from(env::var_os("CODEX_HOME").unwrap());
        let home = std::path::PathBuf::from(env::var_os("HOME").unwrap());
        assert_eq!(desktop, home.join(".codex"));
        let file = desktop.join("config.toml");
        assert_eq!(fs::read_to_string(&file)?, expected.to_str().unwrap());
        assert_eq!(env::current_dir()?, std::path::PathBuf::from(env::var_os("NYX_TEST_CWD").unwrap()));
        fs::write(&file, "session changes")?;
        fs::write(env::var_os("NYX_TEST_SESSION_PATH").unwrap(), home.as_os_str().as_encoded_bytes())?;
        return Ok(());
    }
    let f = Fixture::start()?;
    let root = f.home.path();
    let global = root.join(".codex/config.toml");
    let original = "# keep this comment\nmodel = 'original'\n";
    let other = "model = 'alternate'\n";
    fs::create_dir_all(global.parent().unwrap())?;
    fs::write(&global, original)?;
    let automatic = f.call(&["profile", "backup", "codex"])?;
    assert!(automatic.contains("Saved profile"));
    f.call(&["profile", "backup", "codex", "original"])?;
    let other_file = root.join("alternate.toml");
    fs::write(&other_file, other)?;
    f.call(&["profile", "import", "codex", "alternate", other_file.to_str().unwrap()])?;
    let imported = f.call(&["profile", "import", "codex", other_file.to_str().unwrap()])?;
    let auto_name = imported.trim().strip_prefix("Imported profile ").unwrap();
    assert!(f.call(&["profile", "list", "codex"])?.lines().any(|entry| entry == auto_name));
    symlink(env::current_exe()?, root.join("codex"))?;
    let session_path = root.join("session-path");
    let result = f.command().env("PATH", root)
        .env("NYX_TEST_SESSION_PATH", &session_path)
        .env("NYX_TEST_SESSION_CONTENT", other)
        .env("NYX_TEST_CWD", root)
        .current_dir(root).args(["profile", "run", "codex", "alternate", "--exact", CASE]).output()?;
    ensure!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let session_home = std::path::PathBuf::from(fs::read_to_string(session_path)?);
    assert_eq!(session_home.parent(), Some(root.join(".config/nyx-llm-cli/rust-v1/codex").as_path()));
    assert!(!session_home.exists());
    assert_eq!(fs::read_to_string(&global)?, original);
    assert!(!f.command().args(["profile", "apply", "codex", "alternate"]).output()?.status.success());
    assert_eq!(fs::read_to_string(&global)?, original);
    let result = f.call(&["profile", "apply", "codex", "alternate", "--yes"])?;
    let backup = result.trim().split_once("Previous configuration: ").unwrap().1;
    assert_eq!(fs::read_to_string(&global)?, other);
    let profiles = f.call(&["profile", "list", "codex"])?;
    assert!(profiles.lines().any(|name| name == backup));
    f.call(&["profile", "restore", "codex", backup, "--yes"])?;
    assert_eq!(fs::read_to_string(global)?, original);
    Ok(())
}

#[test]
fn keyboard_backs_up_imports_applies_and_restores_a_global_profile() -> Result<()> {
    let fixture = Fixture::start()?;
    let root = fixture.home.path();
    let config = root.join(".codex/config.toml");
    fs::create_dir(config.parent().unwrap())?;
    let original = b"# original settings\nmodel = 'initial'\n";
    let later_edit = b"# edit made after entering the profiles page\nmodel = 'revised'\n";
    let imported = b"# imported settings\nmodel = 'work'\n";
    fs::write(&config, original)?;
    let start = root.join("project");
    let source = start.join("team files");
    fs::create_dir_all(&source)?;
    fs::write(source.join("my settings.toml"), imported)?;
    fs::write(source.join("unrelated.log"), "not a profile")?;

    let mut command = fixture.command();
    command.env("PATH", root).current_dir(&start);
    let mut terminal = Pty::tui(command)?;
    terminal.expect("NyxID")?;
    // Codex, then Configuration profiles. Opening the page captures the original without typing.
    terminal.send(b"\x1b[B\r\x1b[B\x1b[B\r")?;
    terminal.expect("Browse")?;
    let profiles = fixture.call(&["profile", "list", "codex"])?;
    let original_backup = profiles.lines().next().expect("one automatic backup").to_owned();
    assert_eq!(profiles.lines().count(), 1);
    fs::write(&config, later_edit)?;

    // Use only navigation keys for the directory and then the settings file.
    terminal.send(b"\x1b[F\r")?;
    terminal.expect("team files")?;
    terminal.send(b"\x1b[F\x1b[A\r")?;
    terminal.expect("my settings.toml")?;
    terminal.send(b"\x1b[F\x1b[A\r")?;
    terminal.expect("Imported")?;
    assert_eq!(fs::read(&config)?, later_edit);
    terminal.send(b"\r\r")?;
    terminal.expect("Cancel")?;
    terminal.send(b"\r")?;
    assert_eq!(fs::read(&config)?, later_edit);
    terminal.send(b"\r\x1b[B\r")?;
    terminal.expect("Applied")?;
    assert_eq!(fs::read(&config)?, imported);

    // The automatic pre-switch backup is selected for immediate recovery.
    terminal.send(b"\r\r\x1b[B\r")?;
    terminal.expect("Applied")?;
    terminal.send(b"q")?;
    terminal.expect("\x1b[?1049l")?;
    ensure!(terminal.child.wait()?.success(), "TUI did not exit successfully");
    assert_eq!(fs::read(&config)?, later_edit);
    fixture.call(&["profile", "restore", "codex", &original_backup, "--yes"])?;
    assert_eq!(fs::read(&config)?, original);
    Ok(())
}

#[test]
fn device_authorization_returns_to_the_original_request_after_host_browser_handoff() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let id = "2c7e3f58-1d39-4e38-a453-7284a47601fc";
    let code = "NYX-1234";
    let url = "https://nyx.example/device?user_code=NYX-1234";
    let manual = "https://nyx.example/manual-entry";
    let issued = json!({"verification_uri": manual,
        "verification_uri_complete": url, "user_code": code, "request_id": id});
    let approved = json!({"status":"authenticated","auth":{"auth_kind":"agent_key"},"profile":"nyx-llm"});
    for case in ["approve", "failed", "replaced", "missing"] {
        let fixture = Fixture::start()?;
        let bin = fixture.home.path();
        let pending = fixture.account().join("pending.json");
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        fs::write(bin.join(opener), format!(
            "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"$HOME/links\"\nexit {}\n",
            i32::from(case == "failed")
        ))?;
        fs::write(bin.join("nyxid"), format!(r#"#!/bin/sh
printf '%s\n' "$*" >> "$PATH/calls"
if [ "$2" = resume ]; then echo '{approved}'; else echo '{issued}'; fi
"#))?;
        for tool in [opener, "nyxid"] {
            fs::set_permissions(bin.join(tool), fs::Permissions::from_mode(0o700))?;
        }
        let mut record = json!({"request_id":id, "url":url, "code":code});
        if case == "approve" {
            record["manual_url"] = json!(manual);
        } else {
            // Requests saved by an earlier version have only the original link.
            fs::create_dir_all(fixture.account())?;
            fs::write(&pending, serde_json::to_vec(&record)?)?;
        }

        let mut terminal = Pty::tui(fixture.managed_command())?;
        terminal.expect("NyxID")?;
        terminal.send(b"\r\r")?;
        terminal.expect(if case == "failed" { "Could not open the browser" } else { "Approve access" })?;
        assert_eq!(fs::read_to_string(bin.join("links"))?, format!("{url}\n"));
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(&pending)?)?, record);

        match case {
            "approve" => {
                let cli = fixture.managed_command().args(["login", "--no-wait"]).output()?;
                assert!(cli.status.success());
                let printed = String::from_utf8(cli.stdout)?;
                assert!(printed.contains(&format!("If the link fails, enter the code at {manual}")));
                terminal.send(b"\x1b[H\x1b[B\x1b[B\r")?;
                terminal.expect("access in your")?;
                assert_eq!(fs::read_to_string(bin.join("links"))?, format!("{url}\n{manual}\n"));
                assert_eq!(serde_json::from_slice::<Value>(&fs::read(&pending)?)?, record);
                fixture.signed_in_account()?;
                terminal.send(b"\x1b[H\r")?;
                terminal.expect("Signed in")?;
                let calls = fs::read_to_string(bin.join("calls"))?;
                let mut lines = calls.lines();
                assert!(lines.next().unwrap().starts_with("login --agent-key "));
                let resume = lines.next().unwrap();
                assert!(resume.starts_with(&format!("login resume {id} ")));
                assert!(resume.split_whitespace().any(|arg| arg == "--once"));
                assert_eq!(lines.next(), None, "{calls}");
                assert!(!pending.exists());
            }
            "failed" => {
                terminal.send(b"\x1b[F\r")?;
                terminal.expect("█▀▀▀▀▀█")?;
                terminal.send(b"\x1b")?;
                terminal.expect(code)?;
                assert_eq!(serde_json::from_slice::<Value>(&fs::read(&pending)?)?, record);
            }
            "replaced" => {
                record["request_id"] = json!("b5a69b84-3949-4768-ada8-843637afc2af");
                let replacement = serde_json::to_vec(&record)?;
                fs::write(&pending, &replacement)?;
                terminal.send(b"\r")?;
                terminal.expect("request changed")?;
                assert_eq!(fs::read(&pending)?, replacement);
            }
            "missing" => {
                fs::remove_file(&pending)?;
                terminal.send(b"\r")?;
                terminal.expect("No device sign-in is pending")?;
                assert!(!pending.exists());
            }
            _ => unreachable!(),
        }
        if case != "approve" {
            assert!(!bin.join("calls").exists());
        }
        terminal.send(b"q")?;
        terminal.expect("\x1b[?1049l")?;
        assert!(terminal.child.wait()?.success());
    }
    Ok(())
}

#[test]
fn cli_changes_deployment_only_after_consent_and_keeps_it_after_invalid_input() -> Result<()> {
    let fixture = Fixture::start()?;
    let command = || {
        let mut cmd = fixture.command();
        cmd.env_remove("NYXID_BASE_URL").env_remove("NYXID_TOKEN");
        cmd
    };
    fixture.signed_in_account()?;
    assert!(!command().args(["instance", &fixture.base]).output()?.status.success());
    let accepted = command().args(["instance", &fixture.base, "--yes"]).output()?;
    ensure!(accepted.status.success(), "{}", String::from_utf8_lossy(&accepted.stderr));
    // The selected server is used by the next, independent CLI process.
    let services = command().args(["services", "codex"]).output()?;
    assert!(String::from_utf8(services.stdout)?.contains("work"));
    let invalid = command().args(["instance", "invalid", "--yes"]).output()?;
    assert!(!invalid.status.success());
    let services = command().args(["services", "codex"]).output()?;
    assert!(String::from_utf8(services.stdout)?.contains("work"));
    assert!(!fixture.command().arg("tui").output()?.status.success());
    Ok(())
}

#[test]
fn update_respects_external_ownership_and_the_automatic_update_setting() -> Result<()> {
    use std::os::unix::fs::{symlink, MetadataExt};
    let fixture = Fixture::start()?;
    let root = fixture.home.path();
    let bin = root.join(".local/bin");
    fs::create_dir_all(&bin)?;
    let executable = bin.join("codex");
    symlink(env::current_exe()?, &executable)?;
    let reused = fixture.call(&["install", "codex"])?;
    assert!(reused.contains(executable.to_str().unwrap()));
    let rejected = fixture.command().args(["update", "codex"]).output()?;
    assert!(!rejected.status.success());
    assert!(String::from_utf8(rejected.stderr)?.contains("package manager"));
    let rejected = fixture.command().args(["auto-update", "codex", "on", "--yes"]).output()?;
    assert!(!rejected.status.success());
    fixture.call(&["auto-update", "codex", "off"])?;

    // Model the release installer's durable receipt. The live journey exercises its creation.
    let attributes = executable.metadata()?;
    let tool_state = root.join(".config/nyx-llm-cli/rust-v1/codex");
    fs::create_dir_all(&tool_state)?;
    let receipt = json!({
        "path": executable.canonicalize()?,
        "device": attributes.dev(), "inode": attributes.ino(),
        "ctime": [attributes.ctime(), attributes.ctime_nsec()],
        "installed_at": 1
    });
    fs::write(tool_state.join("user-install.json"), serde_json::to_vec(&receipt)?)?;
    let rejected = fixture.command().args(["auto-update", "codex", "on"]).output()?;
    assert!(!rejected.status.success());
    assert!(fixture.call(&["status"])?.contains("Auto-update: off"));
    fixture.call(&["--yes", "auto-update", "codex", "on"])?;
    assert!(fixture.call(&["status"])?.contains("Auto-update: on"));
    fixture.call(&["auto-update", "codex", "off"])?;
    assert!(fixture.call(&["status"])?.contains("Auto-update: off"));
    Ok(())
}

#[test]
fn unfocused_or_cancelled_confirmation_preserves_the_pending_account() -> Result<()> {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::start()?;
    let root = fixture.home.path();
    let bin = root.join("bin");
    fs::create_dir(&bin)?;
    symlink("/bin/true", bin.join("nyxid"))?;
    let account = fixture.signed_in_account()?;
    let pending = account.join("pending.json");
    fs::write(&pending, serde_json::to_vec(&json!({
        "request_id": "dff2dea4-49b7-4ecf-9d09-4d046201d735",
        "url": format!("{}/approve", fixture.base), "code":"NYX-TEST"
    }))?)?;
    let command = || {
        let mut cmd = fixture.command();
        cmd.env("PATH", &bin).env_remove("NYXID_TOKEN");
        cmd
    };
    let refused = command().arg("logout").output()?;
    assert!(!refused.status.success());
    assert!(String::from_utf8(refused.stderr)?.contains("--yes"));
    assert!(pending.exists());
    let mut interactive = command();
    interactive.arg("logout");
    let mut terminal = Pty::start(interactive)?;
    terminal.expect("[y/N]")?;
    terminal.send(b"\r")?;
    terminal.child.wait()?;
    assert!(pending.exists());

    let mut terminal = Pty::tui(command())?;
    terminal.expect("NyxID")?;
    terminal.send(b"\r\x1b[F\r")?;
    terminal.expect("Cancel")?;
    terminal.send(b"\r")?;
    assert!(pending.exists());
    terminal.send(b"\r")?;
    terminal.expect("Cancel")?;
    terminal.send(b"\x1b")?;
    terminal.expect("status")?;
    assert!(pending.exists());
    terminal.send(b"\r\x1b[B\r")?;
    terminal.expect("Signed out")?;
    terminal.send(b"q")?;
    assert!(terminal.child.wait()?.success());
    assert!(!pending.exists());
    Ok(())
}

fn mock_codex_installer(fixture: &Fixture) -> Result<Command> {
    use std::os::unix::fs::PermissionsExt;
    let mock_bin = fixture.home.path().join("mock-download");
    fs::create_dir(&mock_bin)?;
    // The native installer consumes an HTTPS download. Supply a local shell installer instead.
    fs::write(mock_bin.join("curl"), r#"#!/bin/sh
while [ "$1" != --output ]; do shift; done
cp "$0-installer" "$2"
"#)?;
    fs::write(mock_bin.join("curl-installer"), r#"#!/bin/sh
mkdir -p "$HOME/.local/bin"
printf '%s\n' '#!/bin/sh' 'echo vendor-started "$@"' > "$HOME/.local/bin/codex"
chmod 700 "$HOME/.local/bin/codex"
"#)?;
    fs::set_permissions(mock_bin.join("curl"), fs::Permissions::from_mode(0o755))?;
    let mut command = fixture.command();
    command.env("PATH", format!("{}:/usr/bin:/bin", mock_bin.display()));
    Ok(command)
}

#[test]
fn automatic_start_installs_codex_when_no_client_is_available() -> Result<()> {
    let f = Fixture::start()?;
    let mut cmd = mock_codex_installer(&f)?;
    cmd.current_dir(f.home.path());
    let output = Pty::start(cmd)?.finish(0, 10)?;
    assert_eq!(output.matches("vendor-started").count(), 1, "{output}");
    assert!(output.contains("model=\"personal-model\""), "{output}");
    assert!(f.home.path().join(".local/bin/codex").is_file());
    Ok(())
}

#[test]
fn automatic_start_prefers_compatible_installed_clients_then_reuses_the_saved_choice() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut keys = Fixture::default_keys();
    keys[0]["inference"]["wire_protocol"] = json!("anthropic_messages");
    let f = Fixture::with_keys(keys.clone())?;
    let root = f.home.path();
    let claude = root.join("claude");
    fs::write(&claude, "#!/bin/sh\nprintf 'claude %s\\n' \"$ANTHROPIC_MODEL\"\nexit 23\n")?;
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o700))?;
    let launch = |base: &str, exit| -> Result<String> {
        let mut cmd = f.command();
        cmd.env("NYXID_BASE_URL", base).env("PATH", root).current_dir(root);
        Pty::start(cmd)?.finish(exit, 10)
    };
    // Both protocols work. Only Claude is installed.
    assert!(launch(&f.base, 23)?.contains("claude sample-a"));
    f.mock_login("test-token", &[])?;
    // Adding Codex must not displace the saved Claude model on this deployment.
    assert!(launch(&f.base, 23)?.contains("claude sample-a"));
    assert_eq!(f.call(&["history", "claude", "--json"])?.trim(), "[]");
    let responses = Fixture::start()?;
    launch(&responses.base, 17)?;
    f.check_codex("personal", "personal-model", 1)?;
    // With both clients installed, an unusable Codex connection leaves Claude.
    keys[1]["credential_missing"] = json!(true);
    let messages = Fixture::with_keys(keys)?;
    assert!(launch(&messages.base, 23)?.contains("claude sample-a"));
    Ok(())
}

#[test]
fn keyboard_installs_updates_and_runs_the_client_with_a_model_or_a_saved_profile() -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let fixture = Fixture::start()?;
    let root = fixture.home.path();
    let command = mock_codex_installer(&fixture)?;
    let global = root.join(".codex/config.toml");
    fs::create_dir(global.parent().unwrap())?;
    fs::write(&global, "# original\n")?;
    let mut tui = Pty::tui(command)?;
    tui.expect("NyxID")?;
    tui.send(b"\x1b[B\r\r")?;
    tui.expect("is ready.")?;
    let installed = root.join(".local/bin/codex");
    let first = installed.metadata()?.ino();

    // Update is just above auto-update. Enter cancels by default, Down confirms.
    tui.send(b"\x1b[F\x1b[A\r\r")?;
    assert_eq!(installed.metadata()?.ino(), first);
    tui.send(b"\r\x1b[B\r")?;
    tui.expect("is ready.")?;
    assert_ne!(installed.metadata()?.ino(), first);
    tui.send(b"\x1b[F\r\x1b[B\r")?;
    tui.expect("enabled")?;
    assert!(fixture.call(&["status"])?.contains("Auto-update: on"));
    tui.send(b"\x1b[F\r")?;
    tui.expect("disabled")?;

    // Pick a model, change it via manual entry and restore the first selection.
    tui.send(b"\x1b[H\r\r\r")?;
    tui.expect("Applied model")?;
    assert!(fixture.call(&["status"])?.contains("sample-a"));
    tui.send(b"\x1b[H\r")?;
    tui.expect("exited with status 0")?;
    tui.send(b"\x1b[B\r\r\x1b[F\rmanual-model\r")?;
    tui.expect("Switch Codex model?")?;
    tui.send(b"\x1b[B\r")?;
    tui.expect("manual-model")?;
    assert!(fixture.call(&["status"])?.contains("manual-model"));
    tui.send(b"\x1b[F\x1b[A\x1b[A\r\r")?;
    tui.expect("Cancel")?;
    tui.send(b"\x1b[B\r")?;
    tui.expect("Restored")?;
    assert!(fixture.call(&["status"])?.contains("sample-a"));

    tui.send(b"\x1b[H\x1b[B\x1b[B\r\r\r")?;
    tui.expect("exited with status 0")?;
    tui.send(b"q")?;
    assert!(tui.child.wait()?.success());
    assert_eq!(fs::read(&global)?, b"# original\n");
    let backup = fixture.call(&["profile", "list", "codex"])?;
    let name = backup.lines().next().unwrap();
    assert!(fixture.call(&["profile", "run", "codex", name, "--yes", "-y"])?.contains("--yes -y"));
    assert!(fixture.call(&["run", "codex", "--yes", "-y"])?.contains("--yes -y"));
    Ok(())
}

#[test]
fn keyboard_checks_account_and_switches_servers_with_explicit_confirmation() -> Result<()> {
    let fixture = Fixture::start()?;
    fixture.signed_in_account()?;
    let command = || {
        let mut cmd = fixture.command();
        cmd.env_remove("NYXID_BASE_URL").env_remove("NYXID_TOKEN");
        cmd
    };
    let accepted = command().args(["instance", &fixture.base, "--yes"]).output()?;
    assert!(accepted.status.success());
    let second = Fixture::start()?;
    let mut tui = Pty::tui(command())?;
    tui.expect("NyxID")?;
    tui.send(b"\r\r")?;
    tui.expect("confirmed")?;
    // The last choice is Sign out. Choose the previous item to edit the server address.
    tui.send(b"\x1b[F\x1b[A\r\x15")?;
    tui.send(second.base.as_bytes())?;
    tui.send(b"\r")?;
    tui.expect("Cancel")?;
    tui.send(b"\r")?;
    let persisted = fixture.home.path().join(".config/nyx-llm-cli/rust-v1/nyxid/instance.json");
    assert_eq!(serde_json::from_slice::<String>(&fs::read(&persisted)?)?, fixture.base);
    tui.send(b"\r\x1b[B\r")?;
    tui.expect("saved.")?;
    tui.send(b"q")?;
    assert!(tui.child.wait()?.success());
    assert_eq!(serde_json::from_slice::<String>(&fs::read(persisted)?)?, second.base);
    Ok(())
}

const SIGN_IN_URL: &str = "https://nyx.example/approve?user_code=UX-TEST";
const RENEWED_URL: &str = "https://nyx.example/approve?user_code=NEW-4567";
const SELECT_MODEL: &[&str] = &["configure", "codex", "--service", "work", "--model", "sample-a"];

impl Fixture {
    fn with_login(issued_key: &str) -> Result<Self> {
        let f = Self::start()?;
        f.mock_login(issued_key, &[])?;
        Ok(f)
    }

    fn mock_login(&self, issued_key: &str, failures: &[(&str, i32)]) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let root = self.home.path();
        // Leave the profile empty until the mock CLI delivers the grant.
        fs::create_dir_all(self.account().join(".nyxid/profiles/nyx-llm"))?;
        let issued = json!({"verification_uri":"https://nyx.example/approve",
            "verification_uri_complete":SIGN_IN_URL, "request_id":"abcdef12",
            "user_code":"UX-TEST", "device_code":"private-polling-code"});
        let approved = json!({"status":"authenticated","auth":{"auth_kind":"agent_key"},"profile":"nyx-llm"});
        let renewed = json!({"verification_uri":"https://nyx.example/approve",
            "verification_uri_complete":RENEWED_URL, "request_id":"fedcba98", "user_code":"NEW-4567"});
        for (index, (code, exit)) in failures.iter().enumerate() {
            fs::write(root.join(format!("reply-{index}")), format!("{code} {exit}\n"))?;
        }
        fs::write(root.join("nyxid"), format!(r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$PATH/events"
if [ "$2" = resume ]; then
    n=0
    while [ -f "$PATH/checked-$n" ]; do n=$((n + 1)); done
    : > "$PATH/checked-$n"
    if [ -f "$PATH/reply-$n" ]; then
        read -r code status < "$PATH/reply-$n"
        printf '{{"error":{{"code":"%s"}}}}\n' "$code"
        exit "$status"
    fi
    umask 077
    p="$HOME/.nyxid/profiles/nyx-llm"
    echo agent_key > "$p/auth_kind"
    echo '{}' > "$p/base_url"
    echo '{issued_key}' > "$p/token"
    echo '{approved}'
elif [ -f "$PATH/issued" ]; then
    set -C
    : > "$PATH/renewed"
    echo '{renewed}'
else
    set -C
    : > "$PATH/issued"
    echo '{issued}'
fi
"#, self.base))?;
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        fs::write(root.join(opener), "#!/bin/sh\nprintf 'open %s\\n' \"$1\" >> \"$PATH/events\"\n")?;
        fs::write(root.join("codex"), r#"#!/bin/sh
printf 'client %s\n' "$PWD" >> "$PATH/events"
printf '%s\n' "$@" >> "$PATH/arguments"
printf 'client output\n'
exit 17
"#)?;
        for tool in ["nyxid", opener, "codex"] {
            fs::set_permissions(root.join(tool), fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    fn check_codex(&self, id: &str, model: &str, times: usize) -> Result<()> {
        let args = fs::read_to_string(self.home.path().join("arguments"))?;
        for expected in [
            format!("model=\"{model}\""),
            format!("model_providers.nyxid.query_params._nyxid_via=\"{id}\""),
        ] {
            assert_eq!(args.lines().filter(|arg| *arg == expected).count(), times, "{args}");
        }
        let events = fs::read_to_string(self.home.path().join("events"))?;
        assert_eq!(events.lines().filter(|s| s.starts_with("client ")).count(), times, "{events}");
        Ok(())
    }

    fn managed_command(&self) -> Command {
        let mut cmd = self.command();
        cmd.env_remove("NYXID_TOKEN").env("PATH", self.home.path()).current_dir(self.home.path());
        cmd
    }

    fn check_login(&self, once: bool, client_dir: Option<&std::path::Path>) -> Result<()> {
        let events = fs::read_to_string(self.home.path().join("events"))?;
        let mut lines = events.lines();
        let issue = lines.next().unwrap();
        assert!(issue.starts_with("login --agent-key ") && issue.contains("--no-wait"), "{events}");
        if !once {
            assert_eq!(lines.next().unwrap(), format!("open {SIGN_IN_URL}"));
        }
        let resume = lines.next().unwrap();
        assert!(resume.starts_with("login resume abcdef12 "), "{events}");
        assert_eq!(resume.split_whitespace().any(|arg| arg == "--once"), once);
        if let Some(dir) = client_dir {
            assert_eq!(lines.next().unwrap(), format!("client {}", dir.canonicalize()?.display()));
        }
        assert_eq!(lines.next(), None, "{events}");
        assert!(!self.account().join("pending.json").exists());
        Ok(())
    }
}

#[test]
fn automatic_start_retries_the_same_grant_and_launches_once_without_input() -> Result<()> {
    let f = Fixture::start()?;
    f.mock_login("test-token", &[("login_pending", 10), ("login_unavailable", 19), ("login_rate_limited", 14)])?;
    let project = f.home.path().join("new project");
    fs::create_dir(&project)?;
    let mut cmd = f.managed_command();
    cmd.current_dir(&project);
    let start = Instant::now();
    let output = Pty::start(cmd)?.finish(17, 29)?;
    assert!(start.elapsed() >= Duration::from_secs(20));
    assert!(output.contains(SIGN_IN_URL) && output.contains("█▀▀▀▀▀█"), "{output}");
    assert!(!output.contains("private-polling-code") && !output.contains("test-token"));
    let events = fs::read_to_string(f.home.path().join("events"))?;
    let mut lines = events.lines();
    assert!(lines.next().unwrap().starts_with("login --agent-key "), "{events}");
    assert_eq!(lines.next().unwrap(), format!("open {SIGN_IN_URL}"));
    for _ in 0..4 {
        let resume = lines.next().unwrap();
        assert!(resume.starts_with("login resume abcdef12 ") && resume.contains("--once"), "{events}");
    }
    assert_eq!(lines.next().unwrap(), format!("client {}", project.canonicalize()?.display()));
    assert_eq!(lines.next(), None, "{events}");
    assert!(!f.account().join("pending.json").exists());
    f.check_codex("personal", "personal-model", 1)?;
    Ok(())
}

#[test]
fn automatic_start_replaces_an_expired_device_code_and_resumes_only_the_new_grant() -> Result<()> {
    let f = Fixture::start()?;
    f.mock_login("test-token", &[("login_expired", 12)])?;
    let mut cmd = f.managed_command();
    cmd.arg("start");
    let mut p = Pty::start(cmd)?;
    p.expect(SIGN_IN_URL)?;
    p.expect("NEW-4567")?;
    let pending = f.account().join("pending.json");
    let record: Value = serde_json::from_slice(&fs::read(&pending)?)?;
    assert_eq!(record["request_id"], "fedcba98");
    assert_eq!(record["url"], RENEWED_URL);
    assert_eq!(record["code"], "NEW-4567");
    p.finish(17, 9)?;
    assert!(!pending.exists());
    let events = fs::read_to_string(f.home.path().join("events"))?;
    let mut lines = events.lines();
    for (url, id) in [(SIGN_IN_URL, "abcdef12"), (RENEWED_URL, "fedcba98")] {
        assert!(lines.next().unwrap().starts_with("login --agent-key "), "{events}");
        assert_eq!(lines.next().unwrap(), format!("open {url}"));
        let resume = lines.next().unwrap();
        assert!(resume.starts_with(&format!("login resume {id} ")) && resume.contains("--once"), "{events}");
    }
    assert!(lines.next().unwrap().starts_with("client "));
    assert_eq!(lines.next(), None);
    f.check_codex("personal", "personal-model", 1)?;
    Ok(())
}

#[test]
fn automatic_start_stops_after_denial_or_escape() -> Result<()> {
    for denied in [false, true] {
        let f = Fixture::start()?;
        f.mock_login("test-token", &[("login_denied", 11)])?;
        let mut p = Pty::start(f.managed_command())?;
        p.expect(SIGN_IN_URL)?;
        let pending = f.account().join("pending.json");
        let initial = fs::read(&pending)?;
        if denied {
            let output = p.finish(1, 10)?;
            assert!(output.contains("denied"), "{output}");
            assert!(!pending.exists());
        } else {
            p.send(b"\x1b")?;
            p.finish(0, 2)?;
            assert_eq!(fs::read(&pending)?, initial);
        }
        let events = fs::read_to_string(f.home.path().join("events"))?;
        let mut lines = events.lines();
        assert!(lines.next().unwrap().starts_with("login --agent-key "), "{events}");
        assert_eq!(lines.next().unwrap(), format!("open {SIGN_IN_URL}"));
        if denied {
            assert!(lines.next().unwrap().starts_with("login resume abcdef12 "), "{events}");
        }
        assert_eq!(lines.next(), None, "{events}");
        assert!(f.requests.lock().unwrap().is_empty());
    }
    Ok(())
}

fn check_cli_prompt(stdout: &str, stderr: &str) {
    let prompt = format!("Sign-in URL: {SIGN_IN_URL}\nDevice code: UX-TEST");
    assert_eq!(stderr.matches(&prompt).count(), 1, "{stderr}");
    assert!(!stdout.contains("UX-TEST"));
    for secret in ["abcdef12", "private-polling-code", "test-token", "revoked-fixture-key"] {
        assert!(!stdout.contains(secret) && !stderr.contains(secret));
    }
}

#[test]
fn interactive_cli_signs_in_and_continues_the_requested_operation_once() -> Result<()> {
    for (args, expected, path) in [
        (&["services", "codex"][..], "work\tMy Work", "/api/v1/keys"),
        (&["models", "codex", "--service", "work"][..], "sample-b", "/api/v1/proxy/s/shared/models?_nyxid_via=work"),
        (SELECT_MODEL, "Selected My Work (work) / sample-a", "/api/v1/keys"),
        (&["connect", "codex"][..], "https://nyx.example/connect/llm-openai", "/api/v1/connect-links"),
    ] {
        let f = Fixture::with_login("test-token")?;
        let (out, err) = Pty::cli(f.managed_command(), args, 0)?;
        check_cli_prompt(&out, &err);
        assert_eq!(out.matches(expected).count(), 1, "{args:?} {out}");
        assert_eq!(f.requests.lock().unwrap().iter().filter(|p| p.as_str() == path).count(), 1);
        if args == SELECT_MODEL {
            assert!(f.call(&["status"])?.contains("sample-a"));
        }
        f.check_login(false, None)?;
    }
    Ok(())
}

#[test]
fn interactive_run_and_open_restore_a_missing_key_before_launch() -> Result<()> {
    for args in [&["run", "codex"][..], &["open", "codex", "project"]] {
        let f = Fixture::with_login("test-token")?;
        f.call(SELECT_MODEL)?;
        let account = f.signed_in_account()?;
        fs::remove_file(account.join(".nyxid/profiles/nyx-llm/token"))?;
        let root = f.home.path();
        let project = root.join("project");
        fs::create_dir(&project)?;
        let (out, err) = Pty::cli(f.managed_command(), args, 17)?;
        check_cli_prompt(&out, &err);
        assert_eq!(out.trim(), "client output");
        f.check_login(false, Some(if args[0] == "open" { &project } else { root }))?;
    }
    Ok(())
}

#[test]
fn interactive_cli_retries_a_managed_401_only_once() -> Result<()> {
    for (saved, key, exit) in [
        (true, "test-token", 0),
        (true, "revoked-fixture-key", 1),
        (false, "revoked-fixture-key", 1),
    ] {
        let f = Fixture::with_login(key)?;
        if saved {
            let account = f.signed_in_account()?;
            fs::write(account.join(".nyxid/profiles/nyx-llm/token"), "revoked-fixture-key")?;
        }
        let (out, err) = Pty::cli(f.managed_command(), &["services", "codex"], exit)?;
        check_cli_prompt(&out, &err);
        if exit == 0 {
            assert!(out.contains("work\tMy Work"));
        } else {
            assert!(out.is_empty() && err.contains("401"), "{out} {err}");
        }
        assert_eq!(*f.requests.lock().unwrap(), vec!["/api/v1/keys"; if saved { 2 } else { 1 }]);
        f.check_login(false, None)?;
    }
    Ok(())
}

#[test]
fn cli_does_not_replace_explicit_or_restricted_credentials() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::with_login("test-token")?;
    let token = f.signed_in_account()?.join(".nyxid/profiles/nyx-llm/token");
    let args = &["services", "codex"];
    let mut explicit = f.managed_command();
    explicit.env("NYXID_TOKEN", "rejected-env-key");
    let (out, err) = Pty::cli(explicit, args, 1)?;
    assert!(out.is_empty() && !err.contains("rejected-env-key"));
    assert!(err.contains("401") || err.contains("NYXID_TOKEN"), "{err}");
    assert_eq!(fs::read_to_string(&token)?, "test-token");
    fs::write(&token, "restricted-key")?;
    let (out, err) = Pty::cli(f.managed_command(), args, 1)?;
    assert!(out.is_empty() && err.contains("403") && !err.contains("restricted-key"));
    fs::set_permissions(&token, fs::Permissions::from_mode(0o644))?;
    let (out, err) = Pty::cli(f.managed_command(), args, 1)?;
    assert!(out.is_empty() && !err.is_empty(), "stdout={out:?} stderr={err:?}");
    assert_eq!(*f.requests.lock().unwrap(), ["/api/v1/keys", "/api/v1/keys"]);
    assert!(!f.home.path().join("events").exists());
    Ok(())
}

#[test]
fn noninteractive_cli_reports_how_to_sign_in_without_starting_login() -> Result<()> {
    let f = Fixture::with_login("test-token")?;
    f.call(SELECT_MODEL)?;
    for args in [
        &["services", "codex"][..],
        &["models", "codex", "--service", "work"],
        SELECT_MODEL,
        &["connect", "codex"],
        &["run", "codex"],
        &["open", "codex", "."],
    ] {
        let output = f.managed_command().args(args).output()?;
        let err = String::from_utf8(output.stderr)?;
        assert_eq!(output.status.code(), Some(1), "{args:?} {err}");
        assert!(output.stdout.is_empty() && err.contains("nyx-llm login"), "{args:?} {err}");
        assert!(!err.contains("os error") && !err.contains("UX-TEST"));
    }
    assert!(!f.home.path().join("events").exists());
    assert!(!f.account().join("pending.json").exists());
    Ok(())
}

#[test]
fn keyboard_recovers_the_original_action_from_the_sign_in_page() -> Result<()> {
    for (action, revoked, expected) in [
        ("configure", false, "personal"),
        ("configure", true, "personal"),
        ("launch", false, "exited with status 17"),
        ("verify", true, "confirmed"),
    ] {
        let f = Fixture::with_login("test-token")?;
        if action == "launch" {
            f.call(SELECT_MODEL)?;
        }
        if revoked {
            let account = f.signed_in_account()?;
            fs::write(account.join(".nyxid/profiles/nyx-llm/token"), "revoked-fixture-key")?;
        }
        let mut tui = Pty::tui(f.managed_command())?;
        tui.expect("NyxID")?;
        if action == "verify" {
            tui.send(b"\r\r")?;
        } else {
            // Codex's first item is Configure until a model has been selected.
            tui.send(b"\x1b[B\r\r")?;
        }
        tui.expect("█▀▀▀▀▀█")?;
        let pending: Value = serde_json::from_slice(&fs::read(f.account().join("pending.json"))?)?;
        assert_eq!(pending["request_id"], "abcdef12");
        assert_eq!(pending["code"], "UX-TEST");
        assert_eq!(fs::read_to_string(f.home.path().join("events"))?.lines().count(), 1);
        tui.send(b"\r")?;
        tui.expect(expected)?;
        tui.send(b"q")?;
        assert!(tui.child.wait()?.success());
        f.check_login(true, (action == "launch").then_some(f.home.path()))?;
        if revoked {
            assert_eq!(*f.requests.lock().unwrap(), ["/api/v1/keys", "/api/v1/keys"]);
        }
    }
    Ok(())
}

#[test]
fn cancelling_automatic_sign_in_leaves_the_same_request_for_next_launch() -> Result<()> {
    let f = Fixture::with_login("test-token")?;
    f.call(SELECT_MODEL)?;
    let launch = || -> Result<Pty> {
        let mut tui = Pty::tui(f.managed_command())?;
        tui.expect("NyxID")?;
        tui.send(b"\x1b[B\r\r")?;
        tui.expect(SIGN_IN_URL)?;
        Ok(tui)
    };
    let mut first = launch()?;
    first.send(b"q")?;
    assert!(first.child.wait()?.success());
    let pending = f.account().join("pending.json");
    let original = fs::read(&pending)?;
    assert_eq!(fs::read_to_string(f.home.path().join("events"))?.lines().count(), 1);
    let mut next = launch()?;
    assert_eq!(fs::read(&pending)?, original);
    next.send(b"\r")?;
    next.expect("exited with status 17")?;
    next.send(b"q")?;
    assert!(next.child.wait()?.success());
    f.check_login(true, Some(f.home.path()))?;
    Ok(())
}

#[test]
fn keyboard_keeps_retryable_sign_in_and_leaves_a_finished_request() -> Result<()> {
    let fixture = Fixture::with_login("test-token")?;
    let pending = fixture.account().join("pending.json");
    let url = "https://nyx.example/device?user_code=NX-1234";
    let record = serde_json::to_vec(&json!({
        "request_id": "abcd", "url": url, "code": "NX-1234"
    }))?;
    fs::write(&pending, &record)?;
    let mut tui = Pty::tui(fixture.managed_command())?;
    tui.expect("NyxID")?;
    tui.send(b"\r\r")?;
    tui.expect("Approve access")?;
    let events = fixture.home.path().join("events");
    assert_eq!(fs::read_to_string(&events)?, format!("open {url}\n"));

    // An unavailable CLI leaves the original request open for another attempt.
    fs::remove_file(fixture.home.path().join("nyxid"))?;
    tui.send(b"\r")?;
    tui.expect("Install NyxID first")?;
    assert_eq!(fs::read(&pending)?, record);

    // A denial or expiry clears the request, including in another terminal.
    fs::remove_file(&pending)?;
    tui.send(b"\r")?;
    tui.expect("Install NyxID for this user")?;
    assert!(!pending.exists());
    assert_eq!(fs::read_to_string(events)?, format!("open {url}\n"));
    tui.send(b"q")?;
    assert!(tui.child.wait()?.success());
    Ok(())
}
