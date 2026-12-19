//! Docker live acceptance. The installed NyxID CLI handles the grant and its local credentials.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    thread,
};
use tiny_http::{Header, Request, Response, Server};

const SECRET: &str = "nyxid_ag_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const DEVICE: &str = "nyx_akl_fixture_poll_secret";

#[derive(Default)]
struct Deployment {
    requests: u32,
    polls: u32,
    links: u32,
    connected: bool,
    revoked: bool,
}

impl Deployment {
    fn reply(&mut self, req: &mut Request, base: &str) -> Result<(u16, Value)> {
        let path = req.url().to_owned();
        let method = req.method().as_str().to_owned();
        let mut bytes = String::new();
        req.as_reader().read_to_string(&mut bytes)?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&bytes)?
        };
        let auth = req
            .headers()
            .iter()
            .find(|h| h.field.equiv("authorization"))
            .map(|h| h.value.as_str());
        match (method.as_str(), path.as_str()) {
            ("POST", "/api/v1/auth/agent-key/request") => {
                ensure!(
                    auth.is_none() && body["requested_profile"] == "nyx-llm",
                    "unexpected grant request"
                );
                self.requests += 1;
                Ok((
                    200,
                    json!({"device_code":DEVICE,"user_code":format!("ABCD-{:04}",self.requests),
                   "verification_uri":format!("{base}/login/agent-key"),"expires_in":300,"interval":5}),
                ))
            }
            ("POST", "/api/v1/auth/agent-key/poll") => {
                ensure!(
                    auth.is_none() && body["device_code"] == DEVICE,
                    "unexpected redemption"
                );
                self.polls += 1;
                match self.requests {
                    1 => Ok((400, json!({"error_code":11904}))),
                    2 => Ok((400, json!({"error_code":11901}))),
                    3 if self.polls == 3 => Ok((503, json!({"error":"unavailable"}))),
                    3 => Ok((
                        200,
                        json!({"auth_kind":"agent_key","credential":SECRET,"credential_id":"child",
                        "credential_expires_at":null,"label":"test-cli","api_key":{"id":"parent","name":"nyx-llm",
                        "key_prefix":"nyxid_ag_fixture","owner_type":"personal","owner_id":"fixture","owner_name":"Fixture",
                        "scopes":"read write proxy","allow_all_services":true,"allow_all_nodes":false,"allowed_service_ids":[],
                        "allowed_node_ids":[],"expires_at":null,"rate_limit_per_second":null,"rate_limit_burst":null,"platform":null}}),
                    )),
                    _ => anyhow::bail!("unexpected grant request count"),
                }
            }
            ("POST", "/api/v1/connect-links/complete") => {
                ensure!(
                    auth.is_none() && self.links == 1 && body["token"] == "fixture-link",
                    "unexpected approval"
                );
                self.connected = true;
                Ok((200, json!({"status":"completed","user_service_id":"work"})))
            }
            _ => {
                ensure!(
                    auth == Some(format!("Bearer {SECRET}").as_str()),
                    "expected managed restricted credential at {path}"
                );
                match (method.as_str(), path.as_str()) {
                    ("POST", "/api/v1/connect-links") => {
                        ensure!(
                            body["service_slug"] == "llm-openai",
                            "wrong catalog service"
                        );
                        self.links += 1;
                        Ok((
                            200,
                            json!({"id":"link","connect_url":format!("{base}/connect/fixture-link"),"expires_at":"2030-01-01T00:00:00Z"}),
                        ))
                    }
                    ("GET", "/api/v1/keys") => {
                        let row = json!({"id":"work","label":"Work","name":"OpenAI","connected":true,
                            "proxy_url":format!("{base}/api/v1/proxy/work/{{path}}"),
                            "inference":{"wire_protocol":"openai_responses","model_list":true}});
                        Ok((
                            200,
                            json!({"keys":if self.connected {vec![row]} else {vec![]}}),
                        ))
                    }
                    ("GET", "/api/v1/proxy/work/models") if self.connected => {
                        Ok((200, json!({"data":[{"id":"fixture-model"}]})))
                    }
                    ("DELETE", "/api/v1/auth/agent-key/self") => {
                        self.revoked = true;
                        Ok((200, json!({})))
                    }
                    _ => anyhow::bail!("unexpected call {method} {path}"),
                }
            }
        }
    }
}

fn cli(bin: &Path, home: &Path, base: &str, args: &[&str], success: bool) -> Result<String> {
    let output = Command::new(bin)
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("NYXID_BASE_URL", base)
        .env("LANG", "C.UTF-8")
        .output()
        .with_context(|| format!("running {args:?}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(
        [&stdout, &stderr].iter().all(|s| !s.contains(SECRET) && !s.contains(DEVICE)),
        "credential appeared in terminal output"
    );
    ensure!(
        output.status.success() == success,
        "{args:?} returned {}: {stdout}{stderr}",
        output.status
    );
    Ok(if success { stdout } else { stderr }.into_owned())
}

fn journey(bin: &Path, home: &Path, base: &str, prefilled: bool) -> Result<()> {
    for (n, expected) in [
        (1, "login_denied"),
        (2, "login_expired"),
        (3, "login_unavailable"),
    ] {
        let login = cli(bin, home, base, &["login", "--no-wait"], true)?;
        let code = format!("ABCD-{n:04}");
        let link = login
            .lines()
            .find(|s| s.contains("/login/agent-key"))
            .context("approval URL missing")?;
        let url = url::Url::parse(link.split_whitespace().last().context("empty URL")?)?;
        ensure!(
            url.query_pairs()
                .any(|(k, v)| k == "permissions" && v == "read,write,proxy")
                && url
                    .query_pairs()
                    .any(|(k, v)| k == "key_source" && v == "new"),
            "incorrect grant preferences"
        );
        ensure!(
            login
                .lines()
                .any(|s| s.contains(&code) && !s.contains("://"))
                && url.query_pairs().find(|(key, _)| key == "user_code")
                    .map(|(_, value)| value) == prefilled.then(|| code.as_str().into()),
            "the sign-in page and manual code did not match the official client's grant"
        );
        ensure!(
            cli(bin, home, base, &["login", "--no-wait"], true)? == login,
            "lost pending request"
        );
        ensure!(
            cli(bin, home, base, &["resume"], false)?.contains(expected),
            "expected {expected}"
        );
        if n == 3 {
            ensure!(
                cli(bin, home, base, &["login", "--no-wait"], true)? == login,
                "retry changed the device code"
            );
        }
    }
    cli(bin, home, base, &["resume"], true)?;
    ensure!(
        cli(bin, home, base, &["services", "codex"], true)?
            .trim()
            .is_empty(),
        "initial account has connections"
    );
    let link = cli(bin, home, base, &["connect", "codex"], true)?;
    ensure!(
        link.trim() == format!("{base}/connect/fixture-link"),
        "wrong hosted connection URL"
    );
    // The hosted page submits a simulated vendor credential. The application only receives its link.
    ureq::post(&format!("{base}/api/v1/connect-links/complete"))
        .send_json(json!({"token":"fixture-link","credential":"synthetic-vendor-credential"}))?;
    ensure!(
        cli(bin, home, base, &["services", "codex"], true)?.contains("work\tWork · OpenAI"),
        "new connection unavailable"
    );
    ensure!(
        cli(
            bin,
            home,
            base,
            &["models", "codex", "--service", "work"],
            true
        )?
        .trim()
            == "fixture-model",
        "wrong models"
    );
    cli(
        bin,
        home,
        base,
        &[
            "configure",
            "codex",
            "--service",
            "work",
            "--model",
            "fixture-model",
        ],
        true,
    )?;
    cli(bin, home, base, &["logout"], false)?;
    ensure!(cli(bin, home, base, &["services", "codex"], true)?.contains("work"), "cancelling sign-out lost the account");
    cli(bin, home, base, &["logout", "--yes"], true)?;
    cli(bin, home, base, &["services", "codex"], false)?;
    Ok(())
}

#[test]
#[ignore = "requires an official NyxID binary in the disposable live image"]
fn official_device_login_and_first_connection() -> Result<()> {
    let bin =
        PathBuf::from(env::var_os("NYX_ACCEPTANCE_BIN").context("NYX_ACCEPTANCE_BIN is required")?);
    let installed = match env::var_os("NYX_ACCEPTANCE_NYXID_BIN") {
        Some(binary) => PathBuf::from(binary),
        None => PathBuf::from(env::var_os("HOME").context("HOME")?).join(".local/bin/nyxid"),
    };
    let home = tempfile::tempdir()?;
    let release = home.path().join(".local/bin");
    fs::create_dir_all(&release)?;
    std::os::unix::fs::symlink(installed, release.join("nyxid"))?;
    let version = Command::new(release.join("nyxid"))
        .arg("--version")
        .env_clear()
        .env("HOME", home.path())
        .output()?;
    ensure!(version.status.success(), "the official NyxID client could not start");
    let version = String::from_utf8(version.stdout)?;
    let prefilled = std::env::var_os("NYX_ACCEPTANCE_NYXID_BIN").is_some();
    eprintln!("Verifying {} (prefilled={prefilled})", version.trim());
    let server = Arc::new(Server::http("127.0.0.1:0").map_err(|e| anyhow::anyhow!("{e}"))?);
    let base = format!("http://{}", server.server_addr());
    let service = server.clone();
    let origin = base.clone();
    let worker = thread::spawn(move || -> Result<Deployment> {
        let mut deployment = Deployment::default();
        for mut req in service.incoming_requests() {
            let reply = deployment.reply(&mut req, &origin);
            let (status, body) = reply
                .as_ref()
                .map(|(status, body)| (*status, body.clone()))
                .unwrap_or((500, json!({})));
            req.respond(
                Response::from_string(body.to_string())
                    .with_status_code(status)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            )?;
            reply?;
        }
        Ok(deployment)
    });
    let result = journey(&bin, home.path(), &base, prefilled);
    server.unblock();
    let observed = worker.join().expect("deployment thread failed")?;
    result?;
    ensure!(
        observed.requests == 3
            && observed.polls == 4
            && observed.links == 1
            && observed.connected
            && observed.revoked,
        "unexpected request lifecycle"
    );
    println!(
        "{} handled denial, expiry and resumed approval after HTTP 503. The app created one hosted link, discovered and selected fixture-model, and revoked the issued credential.", version.trim()
    );
    Ok(())
}
