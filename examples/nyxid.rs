//! One-shot provisioning for compose.nyxid.yml. Never print upstream bodies or TOML errors.
#[path = "nyxid/goal.rs"]
mod goal;
use anyhow::{Context, Result, anyhow, ensure};
use rand::{Rng, distributions::Alphanumeric};
use serde_json::{Value, json};
use std::{
    env, fs, io,
    os::fd::FromRawFd,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use url::Url;

struct Provider {
    model: String,
    base: String,
    key: String,
    headers: Vec<Value>,
}

fn provider(input: &str) -> Result<Provider> {
    let cfg: toml::Table = toml::from_str(input).map_err(|_| anyhow!("Invalid Codex TOML"))?;
    let string = |name: &str| {
        cfg.get(name)
            .and_then(toml::Value::as_str)
            .context("Missing model or model_provider")
    };
    ensure!(
        !cfg.contains_key("profile"),
        "Select a top-level provider without a profile"
    );
    let model = string("model")?;
    ensure!(
        !model.is_empty() && model.bytes().all(|b| b.is_ascii_graphic()),
        "Invalid model"
    );
    let name = string("model_provider")?;
    let p = cfg
        .get("model_providers")
        .and_then(|v| v.get(name))
        .context("Missing selected provider")?;
    let field = |name: &str| p.get(name).and_then(toml::Value::as_str);
    ensure!(
        field("wire_api") == Some("responses")
            && p.get("env_key").is_none()
            && p.get("env_http_headers").is_none()
            && p.get("query_params").is_none()
            && p.get("requires_openai_auth")
                .is_none_or(|v| v.as_bool() == Some(false)),
        "Expected a Responses endpoint using a static bearer token"
    );
    let base = field("base_url").context("Missing base_url")?;
    let url = Url::parse(base)?;
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Expected a clean HTTPS base_url"
    );
    let key = field("experimental_bearer_token").context("Missing experimental_bearer_token")?;
    ensure!(
        !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic()),
        "Invalid credential"
    );
    let mut headers = Vec::new();
    if let Some(h) = p.get("http_headers") {
        for (k, v) in h.as_table().context("Invalid provider headers")? {
            ensure!(
                k.eq_ignore_ascii_case("x-openai-actor-authorization"),
                "Unsupported provider header"
            );
            let v = v
                .as_str()
                .filter(|v| !v.is_empty() && !v.contains(['\r', '\n']))
                .context("Invalid header")?;
            headers.push(json!({"name":k,"value":v,"sensitive":true}));
        }
    }
    Ok(Provider {
        model: model.into(),
        base: base.into(),
        key: key.into(),
        headers,
    })
}

fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("Missing response field {k}"))
}

fn request(agent: &ureq::Agent, method: &str, path: &str, key: &str, body: Value) -> Result<Value> {
    let mut r = agent.request(method, &format!("http://127.0.0.1:3001/api/v1/{path}"));
    if !key.is_empty() {
        r = r.set("Authorization", &format!("Bearer {key}"))
    }
    let result = if body.is_null() {
        r.call()
    } else {
        r.send_json(body)
    };
    let response = result.map_err(|err| match err {
        ureq::Error::Status(code, _) => anyhow!("{method} {path}: HTTP {code}"),
        ureq::Error::Transport(e) => anyhow!("{method} {path}: {}", e.kind()),
    })?;
    ensure!(
        (200..300).contains(&response.status()),
        "Unexpected redirect"
    );
    if response.status() == 204 {
        return Ok(Value::Null);
    }
    response.into_json().context("Expected a JSON response")
}

fn account(name: &str) -> Value {
    let password: String = rand::thread_rng()
        .sample_iter(Alphanumeric)
        .take(32)
        .map(char::from)
        .collect();
    json!({"email":format!("{name}@example.test"),"password":password,"client":"cli"})
}

fn device_code(input: impl io::BufRead) -> Result<String> {
    let mut saw_url = false;
    for line in input.lines() {
        let line = line?;
        if let Some(url) = line.strip_prefix("Sign-in URL: ") {
            saw_url = Url::parse(url).is_ok_and(|u| u.has_host());
        } else if let Some(code) = line.strip_prefix("Device code: ") {
            ensure!(saw_url && !code.is_empty(), "Incomplete sign-in prompt");
            return Ok(code.to_owned());
        }
    }
    anyhow::bail!("Missing device code")
}

fn interactive_services(id: &str, approve: impl FnOnce(&str) -> Result<()>) -> Result<()> {
    let home = tempfile::tempdir()?;
    let (mut master, mut slave) = (-1, -1);
    // As in tests/terminal.rs, openpty gives us two distinct owned descriptors.
    let size = libc::winsize { ws_row: 30, ws_col: 110, ws_xpixel: 0, ws_ypixel: 0 };
    ensure!(
        unsafe {
            libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), &size)
        } == 0,
        "Could not open the sign-in terminal"
    );
    let master = unsafe { fs::File::from_raw_fd(master) };
    let slave = unsafe { fs::File::from_raw_fd(slave) };
    let child = Command::new("timeout")
        .args(["-k", "5s", "60s", "nyx-llm", "services", "codex"])
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", env::var_os("PATH").context("Missing client PATH")?)
        .env("NYXID_BASE_URL", env::var("NYXID_BASE_URL")?)
        .stdin(slave.try_clone()?)
        .stderr(slave)
        .stdout(Stdio::piped())
        .spawn()?;
    // Keep the terminal open during blocking resume. Reap the command even on approval failure.
    let approval = device_code(io::BufReader::new(&master)).and_then(|code| approve(&code));
    let output = child.wait_with_output()?;
    approval.with_context(|| format!("Interactive approval failed (services {})", output.status))?;
    ensure!(output.status.success(), "Interactive services failed ({})", output.status);
    let stdout = std::str::from_utf8(&output.stdout)?;
    let mut rows = stdout.lines();
    ensure!(
        rows.next().and_then(|row| row.split_once('\t')).is_some_and(|(key, _)| key == id)
            && rows.next().is_none(),
        "Expected only the approved connection on services stdout"
    );
    println!("Interactive services codex resumed after device approval");
    Ok(())
}

fn verify(agent: &ureq::Agent, token: &str, id: &str) -> Result<()> {
    let body = request(agent, "GET", "keys", token, Value::Null)?;
    let rows = body["keys"].as_array().context("Missing keys")?;
    ensure!(
        rows.len() == 1
            && rows[0]["id"] == id
            && rows[0]["connected"] == true
            && rows[0]["inference"]["wire_protocol"] == "openai_responses",
        "Unexpected authorized service set ({} entries)",
        rows.len()
    );
    Ok(())
}

fn percentile(sorted: &[f64], pct: usize) -> f64 {
    sorted[(sorted.len() * pct).div_ceil(100) - 1]
}

fn measure(agent: &ureq::Agent, token: &str, id: &str) -> Result<()> {
    const CLIENTS: usize = 4;
    const N: usize = 20;
    let start = Instant::now();
    let samples = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..CLIENTS)
            .map(|_| {
                scope.spawn(|| {
                    (0..N)
                        .map(|_| {
                            // Keep the steady load under the server's default 10 requests/s.
                            std::thread::sleep(Duration::from_millis(500));
                            let t = Instant::now();
                            verify(agent, token, id).map(|_| t.elapsed().as_secs_f64() * 1000.)
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().expect("client panicked"))
            .collect::<Vec<_>>()
    });
    let seconds = start.elapsed().as_secs_f64();
    let errors = samples.iter().filter(|v| v.is_err()).count();
    println!(
        "GET /keys: n={} concurrency={CLIENTS} errors={errors} elapsed={seconds:.3}s",
        samples.len()
    );
    let mut times = samples.into_iter().collect::<Result<Vec<_>>>()?;
    times.sort_by(f64::total_cmp);
    let p = |pct| percentile(&times, pct);
    println!(
        "p50={:.2}ms p95={:.2}ms max={:.2}ms {:.1} req/s",
        p(50),
        p(95),
        p(100),
        times.len() as f64 / seconds
    );
    let mut limited = 0;
    for _ in 0..40 {
        match agent
            .get("http://127.0.0.1:3001/api/v1/keys")
            .set("Authorization", &format!("Bearer {token}"))
            .call()
        {
            Ok(r) if r.status() == 200 => {
                let _: Value = r.into_json()?;
            }
            Err(ureq::Error::Status(429, _)) => limited += 1,
            _ => anyhow::bail!("Unexpected burst response"),
        }
    }
    println!("Burst n=40 concurrency=1 HTTP 429={limited}");
    ensure!(limited > 0, "Expected rate limiting");
    std::thread::sleep(Duration::from_secs(1));
    verify(agent, token, id)?;
    println!("Recovered after rate limit");
    Ok(())
}

fn main() -> Result<()> {
    let mode = env::args().nth(1);
    if mode.as_deref() == Some("run-goal") {
        return goal::run();
    }
    let p = if matches!(mode.as_deref(), Some("--codex" | "--skill-goal")) {
        provider(&io::read_to_string(io::stdin())?)?
    } else {
        Provider {
            model: "fixture-model".into(),
            base: "https://api.openai.com/v1".into(),
            key: "fixture-key".into(),
            headers: vec![
                json!({"name":"x-openai-actor-authorization","value":"fixture","sensitive":true}),
            ],
        }
    };
    let http = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(20))
        .build();
    let post = |path: &str, key: &str, body: Value| request(&http, "POST", path, key, body);
    let admin = account("admin");
    post(
        "auth/setup",
        &env::var("NYXID_ADMIN_SETUP_SECRET")?,
        admin.clone(),
    )?;
    let login = post("auth/login", "", admin)?;
    let invite = post(
        "admin/invite-codes",
        field(&login, "access_token")?,
        json!({"max_uses":1}),
    )?;
    let user = account("local");
    let mut registration = user.clone();
    registration["invite_code"] = field(&invite, "code")?.into();
    post("auth/register", "", registration)?;
    let session = post("auth/login", "", user)?;
    let jwt = field(&session, "access_token")?;
    let service = post(
        "keys",
        jwt,
        json!({"service_slug":"llm-openai","label":"Codex","credential":p.key,"endpoint_url":p.base}),
    )?;
    let id = field(&service, "id")?;
    if !p.headers.is_empty() {
        request(
            &http,
            "PUT",
            &format!("user-services/{id}"),
            jwt,
            json!({"default_request_headers":p.headers}),
        )?;
    }
    let grant_for = |name: &str| post(
        "api-keys",
        jwt,
        json!({"name":name,"scopes":"proxy","allowed_service_ids":[id],
        "allow_all_services":false,"allow_all_nodes":false,"allow_auto_connected_services":false}),
    );
    let approve = |grant: &Value, code: &str| -> Result<()> {
        let decision = post("auth/agent-key/approve", jwt, json!({
            "user_code":code,
            "selection":{"kind":"existing","api_key_id":field(grant, "id")?}
        }))?;
        ensure!(decision["ok"] == true, "Local device approval failed");
        Ok(())
    };
    let grant = grant_for("nyx-llm")?;
    let token = field(&grant, "full_key")?;
    verify(&http, token, id)?;
    let code = device_code(io::BufReader::new(fs::File::open("/tmp/sign-in")?))?;
    approve(&grant, &code)?;
    let denied = http
        .get("http://127.0.0.1:3001/api/v1/keys")
        .set("Authorization", "Bearer invalid")
        .call();
    ensure!(
        matches!(denied, Err(ureq::Error::Status(401, _))),
        "Invalid token must return 401"
    );
    verify(&http, token, id)?;
    println!("NyxID service scope, invalid credential and recovery passed");
    measure(&http, token, id)?;
    let interactive = grant_for("nyx-llm-interactive")?;
    interactive_services(id, |next| {
        ensure!(next != code, "Interactive login reused the explicit device code");
        approve(&interactive, next)
    })?;
    fs::write("/tmp/model", p.model)?;
    fs::write("/tmp/connection", id)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn device_prompt_requires_a_url_and_code_before_resume() {
        let prompt = "Sign-in URL: https://example.test/login\r\nDevice code: ABCD-1234\r\n";
        assert_eq!(device_code(prompt.as_bytes()).unwrap(), "ABCD-1234");
        assert!(device_code("Device code: ABCD-1234\n".as_bytes()).is_err());
        assert!(device_code("Sign-in URL: https://example.test\nDevice code: \n".as_bytes()).is_err());
    }

    const CONFIG: &str = r#"
model = "selected"
model_provider = "work"
[model_providers.other]
experimental_bearer_token = "wrong"
[model_providers.work]
wire_api = "responses"
base_url = "https://gateway.example/v1"
experimental_bearer_token = "private"
[model_providers.work.http_headers]
x-openai-actor-authorization = "actor"
"#;
    #[test]
    fn nearest_rank() {
        let sorted: Vec<_> = (1..=80).map(f64::from).collect();
        assert_eq!(percentile(&sorted, 50), 40.);
        assert_eq!(percentile(&sorted, 95), 76.);
        assert_eq!(percentile(&sorted, 100), 80.);
        assert_eq!(percentile(&[2.], 95), 2.);
    }
    #[test]
    fn selected_provider_only() {
        let p = provider(CONFIG).unwrap();
        assert_eq!(p.model, "selected");
        assert_eq!(p.key, "private");
        assert_eq!(p.headers[0]["sensitive"], true);
    }
    #[test]
    fn rejects_bad_inputs_without_echoing_secrets() {
        for input in [
            CONFIG.replace("https:", "http:"),
            CONFIG.replace("/v1", "/v1?key=private"),
            CONFIG.replace("private", ""),
            CONFIG.replace("gateway.example", "private@gateway.example"),
            CONFIG.replace("model =", "profile = 'private'\nmodel ="),
            CONFIG.replace("responses", "chat"),
            CONFIG.replace("experimental_bearer_token", "env_key"),
            CONFIG.replace("x-openai-actor-authorization", "Authorization"),
            format!("{CONFIG} private ???"),
        ] {
            let e = provider(&input).err().expect("invalid config accepted");
            assert!(!format!("{e:#}").contains("private"));
        }
    }
}
