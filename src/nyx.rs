use crate::{
    state::{Selection, Store, Tool, read, write},
    tools::isolated,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    env, fs,
    io::Read,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};
use url::{Host, Url};

const DEFAULT_BASE: &str = "https://nyx-api.chrono-ai.fun";
const PROFILE: &str = "nyx-llm";
const RESPONSE_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Upstream {
    Aelf,
    Official,
}

impl Upstream {
    pub fn label(self) -> &'static str {
        match self {
            Self::Aelf => "llm.aelf.dev",
            Self::Official => "Official provider endpoint",
        }
    }

    fn connect_payload(self, tool: Tool) -> Result<Value> {
        let mut body = json!({"service_slug": tool.catalog()?});
        if let Self::Aelf = self {
            let version = if tool == Tool::Agy { "v1beta" } else { "v1" };
            body["endpoint_url"] = json!(format!("https://llm.aelf.dev/{version}"));
            body["label"] = json!(format!("{} · {}", self.label(), tool.label()));
        }
        Ok(body)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Challenge {
    pub url: String,
    pub code: String,
    request_id: String,
}

#[derive(Clone, Debug)]
pub struct Service {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    model_list: bool,
    pin_instance: bool,
}

pub struct Nyx {
    store: Store,
    pub base: String,
    home: PathBuf,
}

fn env_text(key: &str) -> Result<Option<String>> {
    match env::var(key) {
        Ok(s) => Ok(Some(s)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => bail!("{key} must contain UTF-8 text"),
    }
}

pub fn browser_url(raw: &str) -> Result<Url> {
    ensure!(
        !raw.chars().any(char::is_control),
        "The URL contains a control character"
    );
    let url = Url::parse(raw).context("Enter an absolute URL")?;
    let local = match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(domain)) => domain == "localhost",
        None => false,
    };
    ensure!(
        url.has_host() && (url.scheme() == "https" || (url.scheme() == "http" && local)),
        "NyxID URLs require HTTPS. Loopback addresses also support HTTP"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "Remove the username, password or fragment from the URL"
    );
    Ok(url)
}

fn canonical_base(raw: &str) -> Result<String> {
    let url = browser_url(raw)?;
    ensure!(
        url.query().is_none(),
        "Remove query parameters from the deployment or proxy URL"
    );
    Ok(url.as_str().trim_end_matches('/').into())
}

pub fn http_agent() -> Result<ureq::AgentBuilder> {
    use ureq::rustls::{
        ClientConfig, RootCertStore,
        pki_types::{CertificateDer, pem::PemObject},
    };
    let builder = ureq::AgentBuilder::new().redirects(0);
    let Some(path) = env::var_os("NYXID_CA_CERT").filter(|value| !value.is_empty()) else {
        return Ok(builder);
    };
    let mut roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut added = false;
    for cert in CertificateDer::pem_file_iter(path)
        .context("Could not read the file specified by NYXID_CA_CERT")?
    {
        roots.add(cert.context("NYXID_CA_CERT contains an invalid PEM certificate")?)?;
        added = true;
    }
    ensure!(added, "NYXID_CA_CERT contains no PEM certificates");
    let tls = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(builder.tls_config(std::sync::Arc::new(tls)))
}

pub fn validate_endpoint(base: &str, endpoint: &str) -> Result<String> {
    let endpoint = canonical_base(endpoint)?;
    ensure!(
        browser_url(base)?.origin() == browser_url(&endpoint)?.origin(),
        "The connection URL and the current NyxID deployment must share the same origin"
    );
    Ok(endpoint)
}

pub fn set_base(store: &Store, raw: &str) -> Result<()> {
    let base = canonical_base(raw.trim())?;
    if let Some(override_base) = env_text("NYXID_BASE_URL")? {
        ensure!(
            canonical_base(&override_base)? == base,
            "NYXID_BASE_URL sets the deployment for this process. Update the environment variable first"
        );
    }
    let _lock = store.lock(Tool::Nyxid)?;
    write(&store.dir(Tool::Nyxid).join("instance.json"), &base)
}

fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

impl Nyx {
    pub fn new(store: &Store) -> Result<Self> {
        let base = match env_text("NYXID_BASE_URL")? {
            Some(base) => base,
            None => read(&store.dir(Tool::Nyxid).join("instance.json"))?
                .unwrap_or_else(|| DEFAULT_BASE.to_owned()),
        };
        let base = canonical_base(&base)?;
        let home = store
            .dir(Tool::Nyxid)
            .join("accounts")
            .join(format!("{:x}", Sha256::digest(base.as_bytes())));
        Ok(Self {
            store: store.clone(),
            base,
            home,
        })
    }

    fn pending_path(&self) -> PathBuf {
        self.home.join("pending.json")
    }

    fn profile(&self) -> PathBuf {
        self.home.join(".nyxid/profiles").join(PROFILE)
    }

    fn cli(&self, args: &[&str]) -> Result<Output> {
        let binary = self.store.binary(Tool::Nyxid)?;
        isolated(binary, &self.home)?
            .args(args)
            .args(["--base-url", &self.base, "--profile", PROFILE])
            .current_dir(&self.home)
            .env("NYXID_NO_UPDATE_CHECK", "1")
            .env("NYXID_SKIP_SKILL_SELF_HEAL", "1")
            .stdin(Stdio::null())
            .output()
            .context("Could not run the app's private NyxID client")
    }

    pub fn login(&self) -> Result<Challenge> {
        self.store.install(Tool::Nyxid, false)?;
        self.store.update_due(Tool::Nyxid)?;
        let _lock = self.store.lock(Tool::Nyxid)?;
        if let Some(challenge) = read(&self.pending_path())? {
            return Ok(challenge);
        }
        let output = self.cli(&[
            "login",
            "--agent-key",
            "--key-source",
            "new",
            "--key-name",
            "nyx-llm",
            "--scopes",
            "read,write,proxy",
            "--no-wait",
            "--output",
            "json",
        ])?;
        let response = login_result(&output)?;
        let code = field(&response, "user_code")?;
        let uri = field(&response, "verification_uri_complete")?;
        let url = browser_url(uri)?;
        ensure!(
            !uri.contains(code)
                && !url
                    .query_pairs()
                    .any(|(k, _)| matches!(k.as_ref(), "code" | "user_code" | "device_code")),
            "The approval URL and device code must be separate"
        );
        let challenge = Challenge {
            url: url.into(),
            code: code.into(),
            request_id: field(&response, "request_id")?.into(),
        };
        write(&self.pending_path(), &challenge)?;
        Ok(challenge)
    }

    pub fn resume(&self) -> Result<()> {
        self.resume_with(false)
    }

    pub fn resume_once(&self) -> Result<()> {
        self.resume_with(true)
    }

    fn resume_with(&self, once: bool) -> Result<()> {
        let _lock = self.store.lock(Tool::Nyxid)?;
        let pending: Challenge = read(&self.pending_path())?
            .context("No login request is pending. Start a new login")?;
        let mut args = vec!["login", "resume", &pending.request_id, "--output", "json"];
        if once {
            args.push("--once");
        }
        let output = self.cli(&args)?;
        self.finish_resume(&output)
    }

    fn finish_resume(&self, output: &Output) -> Result<()> {
        if !output.status.success() {
            if let Ok(body) = serde_json::from_slice::<Value>(&output.stdout) {
                let code = body["error"]["code"].as_str();
                if matches!(
                    (output.status.code(), code),
                    (Some(11), Some("login_denied"))
                        | (Some(12), Some("login_expired"))
                        | (Some(13), Some("login_already_delivered"))
                        | (Some(16), Some("login_request_not_found"))
                        | (Some(18), Some("login_code_invalid"))
                        | (Some(23), Some("mfa_step_up_required"))
                ) {
                    remove_file(&self.pending_path())?;
                }
            }
            return login_result(output).map(|_| ());
        }
        let body = login_result(output)?;
        ensure!(
            body["status"] == "authenticated"
                && body["auth"]["auth_kind"] == "agent_key"
                && body["profile"] == PROFILE,
            "NyxID did not confirm Agent Key authorization for this app"
        );
        self.managed_token()?;
        remove_file(&self.pending_path())
    }

    pub fn logout(&self) -> Result<String> {
        let _lock = self.store.lock(Tool::Nyxid)?;
        let output = self.cli(&["logout"])?;
        ensure!(
            output.status.success(),
            "NyxID sign-out failed ({})",
            output.status
        );
        // Upstream reports confirmed revocation separately from local-only sign-out.
        let report = String::from_utf8_lossy(&output.stderr);
        let mut message = if report.contains("server-side revocation could not be confirmed") {
            String::from("Signed out locally. Server-side credential revocation is unconfirmed.")
        } else {
            String::from("Signed out of NyxID for this app.")
        };
        if let Some(pending) = read::<Challenge>(&self.pending_path())? {
            ensure!(
                pending
                    .request_id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() || b == b'-'),
                "Invalid local NyxID login request ID"
            );
            remove_file(
                &self
                    .home
                    .join(".nyxid/pending-logins")
                    .join(format!("{}.json", pending.request_id)),
            )?;
            remove_file(&self.pending_path())?;
        }
        if env_text("NYXID_TOKEN")?.is_some_and(|s| !s.is_empty()) {
            message.push_str(
                " NYXID_TOKEN is still set for this process. Scripts will continue to use it.",
            );
        }
        Ok(message)
    }

    fn managed_token(&self) -> Result<String> {
        let profile = self.profile();
        ensure!(
            fs::read_to_string(profile.join("auth_kind"))
                .context("Sign in to NyxID using this app first")?
                .trim()
                == "agent_key",
            "This action requires an Agent Key authorized for this app"
        );
        let base = fs::read_to_string(profile.join("base_url"))
            .context("The NyxID profile is missing its deployment URL")?;
        ensure!(
            canonical_base(base.trim())? == self.base,
            "The NyxID profile belongs to a different deployment"
        );
        let file = profile.join("token");
        let meta = file
            .symlink_metadata()
            .context("The app's Agent Key credential is missing. Sign in again")?;
        ensure!(
            meta.is_file()
                && meta.permissions().mode() & 0o077 == 0
                && file.canonicalize()? == file,
            "Store the NyxID credential in a private regular file in this app's profile"
        );
        let token = fs::read_to_string(file)?;
        checked_token(token.trim())
    }

    pub fn token(&self) -> Result<String> {
        if let Some(token) = env_text("NYXID_TOKEN")?.filter(|s| !s.is_empty()) {
            let destination =
                env_text("NYXID_BASE_URL")?.unwrap_or_else(|| DEFAULT_BASE.to_owned());
            ensure!(
                canonical_base(&destination)? == self.base,
                "Set NYXID_BASE_URL when using NYXID_TOKEN with a self-hosted deployment"
            );
            return checked_token(&token);
        }
        let _lock = self.store.lock(Tool::Nyxid)?;
        self.managed_token()
    }

    fn request(
        &self,
        endpoint: &str,
        instance: Option<&str>,
        payload: Option<Value>,
    ) -> Result<Value> {
        let url = validate_endpoint(&self.base, endpoint)?;
        let agent = http_agent()?.timeout(Duration::from_secs(20)).build();
        let request = agent
            .request(if payload.is_some() { "POST" } else { "GET" }, &url)
            .set("Accept", "application/json")
            .set("Authorization", &format!("Bearer {}", self.token()?));
        let request = match instance {
            Some(id) => request.query("_nyxid_via", id),
            None => request,
        };
        let response = match payload {
            Some(json) => request.send_json(json),
            None => request.call(),
        }
        .map_err(|error| match error {
            ureq::Error::Status(401, _) => {
                anyhow::anyhow!("NyxID rejected the credential (HTTP 401). Sign in again")
            }
            ureq::Error::Status(403, _) => {
                anyhow::anyhow!("NyxID denied access (HTTP 403). Check the Agent Key permissions and its access to this connection")
            }
            ureq::Error::Status(code, _) => anyhow::anyhow!("NyxID request failed (HTTP {code})"),
            ureq::Error::Transport(err) => anyhow::anyhow!("NyxID network request failed ({})", err.kind()),
        })?;
        ensure!(
            (200..300).contains(&response.status()),
            "NyxID returned an unsuccessful response (HTTP {})",
            response.status()
        );
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(RESPONSE_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= RESPONSE_LIMIT,
            "NyxID response exceeds 4 MiB"
        );
        serde_json::from_slice(&bytes).context("NyxID returned invalid JSON")
    }

    pub fn connect(&self, t: Tool, upstream: Upstream) -> Result<String> {
        let response = self.request(
            &format!("{}/api/v1/connect-links", self.base),
            None,
            Some(upstream.connect_payload(t)?),
        )?;
        Ok(browser_url(field(&response, "connect_url")?)?.into())
    }

    pub fn services(&self, tool: Tool, all: bool) -> Result<Vec<Service>> {
        self.connections(tool, all, None)
    }

    pub fn service(&self, tool: Tool, id: &str) -> Result<Service> {
        self.connections(tool, true, Some(id))?
            .into_iter()
            .next()
            .context("Connection unavailable")
    }

    fn connections(&self, tool: Tool, all: bool, id: Option<&str>) -> Result<Vec<Service>> {
        tool.catalog()?;
        let body = self.request(&format!("{}/api/v1/keys", self.base), None, None)?;
        parse_services(&self.base, tool, &body, all, id)
    }

    pub fn models(&self, service: &Service) -> Result<Vec<String>> {
        if !service.model_list {
            return Ok(Vec::new());
        }
        let body = self.request(
            &format!("{}/models", service.endpoint),
            service.pin_instance.then_some(service.id.as_str()),
            None,
        )?;
        let rows = body["data"]
            .as_array()
            .or_else(|| body["models"].as_array())
            .or_else(|| body.as_array())
            .context("NyxID did not return a model list. Enter the model ID manually")?;
        let mut seen = HashSet::new();
        let mut models = Vec::new();
        for row in rows {
            if let Some(id) = row
                .as_str()
                .or_else(|| row["id"].as_str())
                .or_else(|| row["name"].as_str())
            {
                let id = id.strip_prefix("models/").unwrap_or(id).trim();
                if !id.is_empty() && !id.chars().any(char::is_control) && seen.insert(id) {
                    models.push(id.to_owned());
                }
            }
        }
        Ok(models)
    }

    pub fn selection(&self, s: &Service, model: &str) -> Result<Selection> {
        let model = model.trim();
        ensure!(
            !model.is_empty() && !model.chars().any(char::is_control),
            "Enter a valid model ID"
        );
        Ok(Selection {
            id: s.id.clone(),
            pin_instance: s.pin_instance,
            name: s.name.clone(),
            base: self.base.clone(),
            endpoint: validate_endpoint(&self.base, &s.endpoint)?,
            model: model.into(),
        })
    }
}

fn field<'a>(obj: &'a Value, key: &str) -> Result<&'a str> {
    obj[key]
        .as_str()
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .with_context(|| format!("The NyxID response is missing a valid {key} field"))
}

fn checked_token(raw: &str) -> Result<String> {
    ensure!(
        !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_graphic()),
        "Invalid NyxID credential format"
    );
    Ok(raw.to_owned())
}

fn login_result(output: &Output) -> Result<Value> {
    if output.status.success() {
        return serde_json::from_slice(&output.stdout)
            .context("The NyxID login response contains invalid JSON");
    }
    let payload: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    let code = payload["error"]["code"].as_str().unwrap_or("unknown");
    let message = match code {
        "login_denied" => "Device authorization was denied. Start a new login",
        "login_expired" => "The device code expired. Start a new login",
        "login_already_delivered" => {
            "This grant was already delivered. Check the current profile or sign in again"
        }
        "login_pending" | "login_rate_limited" | "login_resume_busy" => {
            "Resume the same login request later"
        }
        "login_request_not_found" | "login_code_invalid" => {
            "The login request is no longer valid. Start a new login"
        }
        "mfa_step_up_required" => {
            "Complete multi-factor authentication on the approval page, then sign in again"
        }
        "login_destination_mismatch" => {
            "The selected deployment or profile differs from the original login request"
        }
        "login_unsupported" => "This deployment does not support Agent Key device authorization",
        "login_unavailable" => {
            "NyxID is temporarily unavailable. Check your network and resume the same login request"
        }
        "login_storage_failed" => "Could not save the login state. Check the app's data directory",
        _ => "NyxID login command failed",
    };
    bail!("{message} ({code}, {})", output.status)
}

fn usable(row: &Value) -> bool {
    if row["is_active"] == false
        || row["credential_missing"] == true
        || row["execution_unavailable_reason"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
        || (row["credential_source"]["type"] == "org"
            && row["credential_source"]["allowed"] == false)
        || ["status", "connection_status"]
            .iter()
            .any(|k| !row[*k].is_null() && row[*k] != "active")
    {
        return false;
    }
    let platform = row["credential_binding"] == "platform"
        || (row["credential_binding"].is_null()
            && row["auto_connected"] == true
            && row["api_key_id"].is_null());
    if platform {
        row["platform_key_available"] == true
    } else {
        row["connected"] == true
    }
}

fn parse_services(
    base: &str,
    t: Tool,
    body: &Value,
    all: bool,
    id: Option<&str>,
) -> Result<Vec<Service>> {
    let rows = body["keys"]
        .as_array()
        .or_else(|| body.as_array())
        .context("The NyxID response is missing the connection list")?;
    let mut services = Vec::new();
    for row in rows.iter().filter(|row| {
        usable(row)
            && (row["service_type"].is_null() || row["service_type"] == "http")
            && id.is_none_or(|id| row["id"] == id)
    }) {
        let inference = &row["inference"];
        let matches = match t {
            Tool::Codex => inference["wire_protocol"] == "openai_responses",
            Tool::Claude => inference["wire_protocol"] == "anthropic_messages",
            Tool::Agy => row["catalog_service_slug"] == "llm-google-ai",
            Tool::Nyxid => bail!("Select a model client"),
        };
        if !matches && !all {
            continue;
        }
        let id = field(row, "id")?;
        // The slug route plus the explicit instance selector is shared by the
        // official CLI and the server. Use the configured deployment authority.
        let slug = row["slug"].as_str().filter(|s| !s.is_empty());
        let endpoint = if let Some(slug) = slug {
            ensure!(
                slug.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
                "Invalid connection slug"
            );
            format!("{base}/api/v1/proxy/s/{slug}")
        } else {
            let raw = field(row, "proxy_url")?.trim_end_matches('/');
            validate_endpoint(base, raw.strip_suffix("/{path}").unwrap_or(raw))?
        };
        // Root upstreams expect the vendor API version in each request. A
        // versioned upstream already supplies it when NyxID joins the paths.
        let endpoint = match row["endpoint_url"]
            .as_str()
            .and_then(|raw| Url::parse(raw).ok())
        {
            Some(url) if url.path() == "/" => {
                let version = if t == Tool::Agy { "v1beta" } else { "v1" };
                format!("{endpoint}/{version}")
            }
            _ => endpoint,
        };
        let name = ["catalog_service_name", "name", "slug"]
            .iter()
            .find_map(|k| field(row, k).ok())
            .unwrap_or(id)
            .trim();
        let label = field(row, "label").unwrap_or("").trim();
        let name = if label.is_empty() || label == name {
            name.into()
        } else {
            format!("{label} · {name}")
        };
        services.push(Service {
            id: id.into(),
            name,
            endpoint,
            pin_instance: slug.is_some(),
            model_list: inference["model_list"] == true || t == Tool::Agy,
        });
    }
    Ok(services)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{fs::symlink, process::ExitStatusExt};
    use tempfile::TempDir;

    fn fixture(dir: &TempDir) -> Result<Nyx> {
        let root = dir.path().canonicalize()?;
        Ok(Nyx {
            store: Store(root.clone()),
            home: root.join("fixture"),
            base: "https://nyx.example".into(),
        })
    }

    #[test]
    fn base_and_proxy_share_authority_and_transport() -> Result<()> {
        assert_eq!(
            validate_endpoint("https://nyx.example:443", "https://nyx.example/path/")?,
            "https://nyx.example/path"
        );
        for bad in [
            "https://nyx.example:8443/path",
            "https://other.example/path",
            "https://secret@nyx.example/path",
            "https://nyx.example/path?token=x",
            "https://nyx.example/path#ref",
            "http://nyx.example/path",
            "file:///etc/passwd",
        ] {
            assert!(
                validate_endpoint("https://nyx.example", bad).is_err(),
                "{bad}"
            );
        }
        assert!(canonical_base("http://[::1]:8000/").is_ok());
        assert!(canonical_base("http://127.0.0.1:8000/").is_ok());
        Ok(())
    }

    #[test]
    fn managed_credential_requires_matching_profile_mode_destination_and_private_file() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let nyx = fixture(&dir)?;
        let profile = nyx.profile();
        fs::create_dir_all(&profile)?;
        fs::write(profile.join("auth_kind"), "account_session")?;
        fs::write(profile.join("base_url"), &nyx.base)?;
        fs::write(profile.join("access_token"), "account-secret")?;
        let token = profile.join("token");
        fs::write(&token, "restricted-secret")?;
        fs::set_permissions(&token, fs::Permissions::from_mode(0o600))?;
        assert!(nyx.managed_token().is_err());
        fs::write(profile.join("auth_kind"), "agent_key")?;
        fs::write(profile.join("base_url"), "https://other.example")?;
        assert!(nyx.managed_token().is_err());
        fs::write(profile.join("base_url"), &nyx.base)?;
        assert_eq!(nyx.managed_token()?, "restricted-secret");
        fs::set_permissions(&token, fs::Permissions::from_mode(0o640))?;
        assert!(nyx.managed_token().is_err());
        fs::remove_file(&token)?;
        symlink(profile.join("access_token"), &token)?;
        assert!(nyx.managed_token().is_err());
        Ok(())
    }

    #[test]
    fn discovery_preserves_instances_and_filters_protocol_and_credentials() -> Result<()> {
        let base = "https://nyx.example";
        let service = json!({"id":"work","label":"Work","catalog_service_name":"OpenAI",
            "proxy_url":"https://nyx.example/api/v1/proxy/work/{path}", "connected":true,
            "credential_binding":"user","inference":{"wire_protocol":"openai_responses","model_list":true}});
        let mut rows = vec![service.clone()];
        for (field, value) in [
            ("is_active", json!(false)),
            ("credential_missing", json!(true)),
            ("execution_unavailable_reason", json!("revoked")),
            ("connection_status", json!("expired")),
            ("credential_source", json!({"type":"org","allowed":false})),
            ("connected", json!(false)),
            ("inference", json!({"wire_protocol":"anthropic_messages"})),
        ] {
            let mut row = service.clone();
            row[field] = value;
            rows.push(row);
        }
        let mut second = service.clone();
        second["id"] = json!("personal");
        second["label"] = json!("Personal");
        second["connected"] = json!(false);
        second["credential_binding"] = json!("platform");
        second["platform_key_available"] = json!(true);
        second["proxy_url"] = json!("https://nyx.example/api/v1/proxy/personal/{path}");
        rows.push(second);
        let matches = parse_services(base, Tool::Codex, &json!({"keys":rows}), false, None)?;
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].name, "Work · OpenAI");
        assert_eq!(
            matches[1].endpoint,
            "https://nyx.example/api/v1/proxy/personal"
        );
        assert!(matches[0].model_list);
        let mut bad = service;
        bad["proxy_url"] = json!("https://other.example/api/v1/proxy/work/{path}");
        assert!(parse_services(base, Tool::Codex, &json!([bad]), false, None).is_err());
        Ok(())
    }

    #[test]
    fn transient_resume_preserves_same_request_and_terminal_resume_clears_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let nyx = fixture(&dir)?;
        let challenge = Challenge {
            request_id: "handle".into(),
            code: "ABCD-1234".into(),
            url: "https://nyx.example/login".into(),
        };
        for (exit, code, retained) in [
            (10, "login_pending", true),
            (14, "login_rate_limited", true),
            (19, "login_unavailable", true),
            (21, "login_storage_failed", true),
            (11, "login_denied", false),
            (12, "login_expired", false),
            (11, "unrecognized", true),
        ] {
            write(&nyx.pending_path(), &challenge)?;
            let output = Output {
                status: std::process::ExitStatus::from_raw(exit << 8),
                stdout: serde_json::to_vec(&json!({"error":{"code":code}}))?,
                stderr: vec![],
            };
            assert!(nyx.finish_resume(&output).is_err());
            let stored = read::<Challenge>(&nyx.pending_path())?;
            assert_eq!(
                stored.map(|c| c.request_id),
                retained.then(|| challenge.request_id.clone())
            );
        }
        Ok(())
    }
}
