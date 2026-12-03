//! Exercise the shipped binary and terminal inside the disposable acceptance image.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File},
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    process::{Child, Command},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tiny_http::{Response, Server};

struct Fixture {
    home: TempDir,
    server: Arc<Server>,
    worker: Option<thread::JoinHandle<()>>,
    base: String,
}
impl Fixture {
    fn start() -> Result<Self> {
        let home = tempfile::tempdir()?;
        let server = Arc::new(Server::http("127.0.0.1:0").map_err(|e| anyhow::anyhow!("{e}"))?);
        let base = format!("http://{}", server.server_addr());
        let srv = server.clone();
        let worker = thread::spawn(move || {
            for mut req in srv.incoming_requests() {
                let auth = req.headers().iter().any(|h| {
                    h.field.equiv("authorization") && h.value.as_str() == "Bearer test-token"
                });
                let (status, body) = if !auth {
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
                            if req.method() == &tiny_http::Method::Post
                                && request["endpoint_url"]
                                    == format!("https://llm.aelf.dev/{version}")
                            {
                                (
                                    200,
                                    json!({"connect_url":format!("https://nyx.example/connect/{slug}")}),
                                )
                            } else {
                                (400, json!({}))
                            }
                        }
                        "/api/v1/keys" => (
                            200,
                            json!({"keys":(["work", "personal"].map(|id| json!({
                                "id":id, "slug":"shared", "name":"My Work", "connected":true,
                                "credential_binding":"user", "endpoint_url":if id=="personal" {"https://gateway.example/"} else {"https://gateway.example/v1"}, "proxy_url":"https://canonical.example/proxy/{path}",
                                "inference":{"wire_protocol":"openai_responses","model_list":true}
                            })))}),
                        ),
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
        })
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
    assert!(f.call(&["services", "claude"])?.is_empty());
    assert!(
        f.call(&["services", "claude", "--all"])?
            .contains("personal")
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
        f.call(&["configure", "codex", "--service", "work", "--model", model])?;
    }
    let h: Vec<Value> = serde_json::from_str(&f.call(&["history", "codex", "--json"])?)?;
    assert_eq!(h.len(), 1);
    f.call(&["restore", "codex", h[0]["snapshot_id"].as_str().unwrap()])?;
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
    slave: File,
    child: Child,
}
impl Pty {
    fn start(mut cmd: Command) -> Result<Self> {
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
        cmd.stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave.try_clone()?);
        let child = cmd.spawn()?;
        Ok(Self {
            master,
            slave,
            child,
        })
    }
    fn expect(&mut self, text: &str) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut bytes = Vec::new();
        while !bytes.windows(text.len()).any(|w| w == text.as_bytes())
            && !printable_text(&bytes).contains(text)
        {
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
            let n = self.master.read(&mut buf)?;
            ensure!(n != 0, "终端已关闭");
            bytes.extend_from_slice(&buf[..n]);
        }
        Ok(())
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
fn keyboard_selects_model_and_restores_terminal() -> Result<()> {
    let f = Fixture::start()?;
    let mut p = Pty::start(f.command())?;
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
        unsafe { libc::tcgetattr(p.slave.as_raw_fd(), mode.as_mut_ptr()) } == 0,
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
    }
    let dir = tempfile::tempdir()?;
    let mut command = fixture.command();
    command.env("NYX_LLM_BROWSER_DIR", dir.path());
    let mut terminal = Pty::start(command)?;
    terminal.expect("NyxID")?;
    terminal.send(b"\x1b[B\r")?;
    terminal.expect("Install Codex")?;
    terminal.send(b"\x1b[B\r")?;
    terminal.expect("My Work")?;
    terminal.send(b"\x1b[F\r")?;
    terminal.expect("llm.aelf.dev")?;
    terminal.send(b"\r")?;
    terminal.expect("\x1b[?1049l")?;
    assert_eq!(terminal.child.wait()?.code(), Some(79));
    assert_eq!(fs::read_to_string(dir.path().join("tool"))?, "codex");
    assert_eq!(
        fs::read_to_string(dir.path().join("url"))?,
        "https://nyx.example/connect/llm-openai"
    );
    let mut resumed = fixture.command();
    resumed
        .env("NYX_LLM_BROWSER_DIR", dir.path())
        .env("NYX_LLM_BROWSER_RESULT", "failed");
    let mut terminal = Pty::start(resumed)?;
    terminal.expect("Could not open the browser")?;
    assert!(!dir.path().join("url").exists());
    terminal.send(b"\r")?;
    terminal.expect("My Work")?;
    terminal.send(b"q")?;
    terminal.expect("\x1b[?1049l")?;
    assert!(terminal.child.wait()?.success());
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
    let mut tui = Pty::start(command("first"))?;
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
    f.call(&["profile", "backup", "codex", "original"])?;
    let other_file = root.join("alternate.toml");
    fs::write(&other_file, other)?;
    f.call(&["profile", "import", "codex", "alternate", other_file.to_str().unwrap()])?;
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
    f.call(&["profile", "apply", "codex", "alternate"])?;
    assert_eq!(fs::read_to_string(&global)?, other);
    let profiles = f.call(&["profile", "list", "codex"])?;
    let backup = profiles.lines().find(|name| !["original", "alternate"].contains(name)).unwrap();
    f.call(&["profile", "restore", "codex", backup])?;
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
    let later_edit = b"# edit made after the named backup\nmodel = 'revised'\n";
    let imported = b"# imported settings\nmodel = 'work'\n";
    fs::write(&config, original)?;
    fs::write(root.join("my settings.toml"), imported)?;

    let mut command = fixture.command();
    command.env("PATH", root).current_dir(root);
    let mut terminal = Pty::start(command)?;
    terminal.expect("NyxID")?;
    // Select Codex, open Configuration profiles, and name the default backup.
    terminal.send(b"\x1b[B\r\x1b[B\x1b[B\r\rOriginal settings\r")?;
    terminal.expect("Saved profile Original settings.")?;

    fs::write(&config, later_edit)?;
    // The named backup is selected. Move up to Import, enter the path, then the name.
    terminal.send(b"\x1b[A\rmy settings.toml\rWork settings\r")?;
    terminal.expect("Saved profile Work settings.")?;
    assert_eq!(fs::read(&config)?, later_edit);

    terminal.send(b"\r\r")?;
    terminal.expect("Applied Work settings globally.")?;
    assert_eq!(fs::read(&config)?, imported);

    // Applying a profile selects its automatic backup for an immediate undo.
    terminal.send(b"\r\r")?;
    terminal.send(b"q")?;
    terminal.expect("\x1b[?1049l")?;
    ensure!(terminal.child.wait()?.success(), "TUI did not exit successfully");
    assert_eq!(fs::read(&config)?, later_edit);
    let names = fixture.call(&["profile", "list", "codex"])?;
    assert!(names.lines().any(|name| name == "Original settings"));
    assert!(names.lines().any(|name| name == "Work settings"));
    Ok(())
}

#[test]
fn device_authorization_returns_to_the_original_request_after_host_browser_handoff() -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::symlink;

    let fixture = Fixture::start()?;
    let bin = fixture.home.path().join("bin");
    fs::create_dir(&bin)?;
    // The persisted pending request can be opened without issuing a second login.
    symlink(env::current_exe()?, bin.join("nyxid"))?;
    let account = fixture.home.path().join(".config/nyx-llm-cli/rust-v1/nyxid/accounts")
        .join(format!("{:x}", Sha256::digest(fixture.base.as_bytes())));
    fs::create_dir_all(&account)?;
    let pending = account.join("pending.json");
    let id = "2c7e3f58-1d39-4e38-a453-7284a47601fc";
    let url = "https://nyx.example/device";
    let code = "NYX-1234";
    let record = serde_json::to_vec(&json!({"request_id":id, "url":url, "code":code}))?;
    let handoff = tempfile::tempdir()?;
    let command = || {
        let mut command = fixture.command();
        command.env("PATH", &bin).env("NYX_LLM_BROWSER_DIR", handoff.path());
        command
    };
    for (browser_result, changed) in [("opened", false), ("failed", false), ("opened", true)] {
        fs::write(&pending, &record)?;
        let mut terminal = Pty::start(command())?;
        terminal.expect("NyxID")?;
        terminal.send(b"\r\r")?;
        terminal.expect(code)?;
        terminal.send(b"\r")?;
        terminal.expect("\x1b[?1049l")?;
        assert_eq!(terminal.child.wait()?.code(), Some(79));
        assert_eq!(fs::read_to_string(handoff.path().join("url"))?, url);
        assert_eq!(fs::read(&pending)?, record);
        if changed {
            fs::remove_file(&pending)?;
        }
        let mut resumed = command();
        resumed.env("NYX_LLM_BROWSER_RESULT", browser_result);
        let mut terminal = Pty::start(resumed)?;
        if changed {
            terminal.expect("no longer pending")?;
            assert!(!pending.exists());
        } else {
            terminal.expect(code)?;
            if browser_result == "opened" {
                // Continue sign-in is selected. Move to Show QR code, then return.
                terminal.send(b"\x1b[B\r")?;
            } else {
                // The unavailable browser leaves Open authorization page selected.
                terminal.send(b"\x1b[F\r")?;
            }
            terminal.expect("█▀▀▀▀▀█")?;
            terminal.send(b"\x1b")?;
            terminal.expect("NyxID devic")?;
            assert_eq!(fs::read(&pending)?, record);
        }
        assert!(!handoff.path().join("url").exists());
        terminal.send(b"q")?;
        terminal.expect("\x1b[?1049l")?;
        assert!(terminal.child.wait()?.success());
    }
    Ok(())
}
