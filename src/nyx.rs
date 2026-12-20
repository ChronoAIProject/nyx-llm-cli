use crate::{
    state::{Selection, Settings, Store, Tool, read, write},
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

#[derive(Debug)]
pub struct SignInRejected;

impl std::fmt::Display for SignInRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NyxID rejected the credentials (HTTP 401). Sign in again.")
    }
}
impl std::error::Error for SignInRejected {}

#[derive(Debug)]
pub struct SignInRequired;

impl std::fmt::Display for SignInRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("No saved NyxID sign-in for this deployment")
    }
}

impl std::error::Error for SignInRequired {}

#[derive(Debug)]
pub struct SignInExpired;

impl std::fmt::Display for SignInExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The device code has expired. Start a new sign-in (login_expired)")
    }
}

impl std::error::Error for SignInExpired {}

#[derive(Debug)]
pub struct SignInPending(String);

impl std::fmt::Display for SignInPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SignInPending {}

pub fn using_env_token() -> bool {
    env::var_os("NYXID_TOKEN").is_some_and(|v| !v.is_empty())
}

pub fn needs_sign_in(error: &anyhow::Error) -> bool {
    error.is::<SignInRequired>() || (error.is::<SignInRejected>() && !using_env_token())
}

fn credential_error(error: std::io::Error) -> anyhow::Error {
    if error.kind() == std::io::ErrorKind::NotFound {
        SignInRequired.into()
    } else {
        anyhow::Error::new(error).context("Could not read the NyxID app profile")
    }
}

const DEFAULT_BASE: &str = "https://nyx-api.chrono-ai.fun";
const PROFILE: &str = "nyx-llm";
const RESPONSE_LIMIT: u64 = 4 * 1024 * 1024;
pub const PLATFORM_ID: &str = "nyxid-platform";

pub fn platform_endpoint(base: &str) -> String {
    format!("{base}/api/v1/llm/gateway/v1/chat/completions")
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_url: Option<String>,
    pub code: String,
    pub request_id: String,
}

#[derive(Clone, Debug)]
pub struct Service {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    model_list: bool,
    pin_instance: bool,
    platform_catalog: Option<Vec<String>>,
}

impl Service {
    fn platform(base: &str) -> Self {
        Self {
            id: PLATFORM_ID.into(),
            name: "NyxID Platform (billed separately)".into(),
            endpoint: platform_endpoint(base),
            model_list: true,
            pin_instance: false,
            platform_catalog: None,
        }
    }
}

enum ModelRequest<'a> {
    Provider(&'a Service),
    Platform(Option<&'a str>),
}

pub struct ConnectLink {
    pub url: String,
    pub id: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum LinkStatus {
    Pending,
    Completed(Option<String>),
    Expired,
    Cancelled,
}

#[derive(Debug)]
pub struct TemporaryReadFailure;

impl std::fmt::Display for TemporaryReadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NyxID is temporarily unavailable")
    }
}
impl std::error::Error for TemporaryReadFailure {}

pub struct Nyx {
    store: Store,
    pub base: String,
    home: PathBuf,
}

fn env_text(key: &str) -> Result<Option<String>> {
    match env::var(key) {
        Ok(s) => Ok(Some(s)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => bail!("{key} must contain valid UTF-8 text"),
    }
}

pub fn browser_url(raw: &str) -> Result<Url> {
    ensure!(!raw.chars().any(char::is_control), "The URL contains control characters");
    let url = Url::parse(raw).context("Enter an absolute URL")?;
    let local = match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(domain)) => domain == "localhost",
        None => false,
    };
    ensure!(
        url.has_host() && (url.scheme() == "https" || (url.scheme() == "http" && local)),
        "NyxID URLs require HTTPS except on loopback addresses, where HTTP is allowed"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "URLs cannot contain a username, password, or fragment"
    );
    Ok(url)
}

/// NyxID may use a separate web frontend for approval. Its manual link
/// establishes that browser origin. The prefilled link can carry the public
/// user code and requested grant preferences; the polling credential stays local.
fn sign_in_challenge(response: &Value, deployment: &str) -> Result<Challenge> {
    let code = field(response, "user_code")?;
    let public_link = |raw: &str| -> Option<Url> {
        let url = browser_url(raw).ok()?;
        let safe = url.query_pairs().all(|(key, value)| match key.as_ref() {
            "device_code" => false,
            "code" | "user_code" => value == code,
            _ => true,
        });
        safe.then_some(url)
    };
    let manual = response["verification_uri"].as_str().and_then(public_link);
    let browser_origin = manual.as_ref().map(Url::origin)
        .unwrap_or(browser_url(deployment)?.origin());
    let complete = response["verification_uri_complete"].as_str()
        .and_then(public_link)
        .filter(|url| url.origin() == browser_origin);
    let url = complete.as_ref().or(manual.as_ref())
        .context("NyxID did not provide a usable sign-in page. Start sign-in again")?;
    Ok(Challenge {
        url: url.to_string(),
        manual_url: manual.as_ref().filter(|page| *page != url).map(Url::to_string),
        code: code.into(),
        request_id: field(response, "request_id")?.into(),
    })
}

fn canonical_base(raw: &str) -> Result<String> {
    let url = browser_url(raw)?;
    ensure!(url.query().is_none(), "Deployment and proxy URLs cannot contain query parameters");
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
    for cert in CertificateDer::pem_file_iter(path).context("Could not read the file specified by NYXID_CA_CERT")? {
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
        "The connection URL must have the same origin as the current NyxID deployment"
    );
    Ok(endpoint)
}

pub fn set_base(store: &Store, raw: &str) -> Result<()> {
    let base = canonical_base(raw.trim())?;
    if let Some(override_base) = env_text("NYXID_BASE_URL")? {
        ensure!(
            canonical_base(&override_base)? == base,
            "Change NYXID_BASE_URL to select a different deployment for this process"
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
    pub fn settings(&self, tool: Tool) -> Result<Settings> {
        Ok(self.store.settings(tool)?.for_deployment(&self.base))
    }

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

    pub fn pending_challenge(&self) -> Result<Option<Challenge>> {
        read(&self.pending_path())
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
            .context("Could not run the installed NyxID client")
    }

    pub fn login(&self) -> Result<Challenge> {
        self.store.install(Tool::Nyxid, false)?;
        self.store.update_due(Tool::Nyxid)?;
        let _lock = self.store.lock(Tool::Nyxid)?;
        if let Some(challenge) = self.pending_challenge()? {
            return Ok(challenge);
        }
        self.issue_challenge(None)
    }

    pub fn renew(&self, expired_id: &str) -> Result<Challenge> {
        let _lock = self.store.lock(Tool::Nyxid)?;
        ensure!(
            self.pending_challenge()?.is_none(),
            "The sign-in request changed. Reopen the pending request"
        );
        ensure!(
            Self::new(&self.store)?.base == self.base,
            "NyxID deployment changed. Reopen the operation."
        );
        self.issue_challenge(Some(expired_id))
    }

    fn issue_challenge(&self, expired_id: Option<&str>) -> Result<Challenge> {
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
        let response = login_result(&output, None)?;
        let challenge = sign_in_challenge(&response, &self.base)?;
        ensure!(
            expired_id != Some(challenge.request_id.as_str()),
            "NyxID returned the expired request. Start a new sign-in"
        );
        write(&self.pending_path(), &challenge)?;
        Ok(challenge)
    }

    pub fn resume(&self, displayed: Option<&str>) -> Result<()> {
        self.resume_with(displayed, false)
    }

    pub fn resume_once(&self, displayed: &str) -> Result<()> {
        self.resume_with(Some(displayed), true)
    }

    fn resume_with(&self, displayed: Option<&str>, once: bool) -> Result<()> {
        let _lock = self.store.lock(Tool::Nyxid)?;
        let pending: Challenge =
            read(&self.pending_path())?.context("No device sign-in is pending. Start a new sign-in")?;
        let mut args = vec!["login", "resume", &pending.request_id, "--output", "json"];
        if let Some(id) = displayed {
            ensure!(
                pending.request_id == id,
                "The sign-in request changed. Reopen the pending request"
            );
        }
        ensure!(
            Self::new(&self.store)?.base == self.base,
            "NyxID deployment changed. Reopen the operation."
        );
        if once {
            args.push("--once");
        }
        let output = self.cli(&args)?;
        self.finish_resume(&output)
    }

    fn finish_resume(&self, output: &Output) -> Result<()> {
        let body = login_result(output, Some(&self.pending_path()))?;
        ensure!(
            body["status"] == "authenticated"
                && body["auth"]["auth_kind"] == "agent_key"
                && body["profile"] == PROFILE,
            "NyxID did not confirm the Agent Key grant for this app"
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
            String::from("Local sign-in cleared. Server-side revocation is unconfirmed.")
        } else {
            String::from("Signed out of NyxID for this app.")
        };
        if let Some(pending) = read::<Challenge>(&self.pending_path())? {
            ensure!(
                pending
                    .request_id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() || b == b'-'),
                "Invalid local NyxID authorization handle"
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
            message.push_str(" Scripts will continue to use NYXID_TOKEN while it is set.");
        }
        Ok(message)
    }

    fn managed_token(&self) -> Result<String> {
        let profile = self.profile();
        let auth_kind = fs::read_to_string(profile.join("auth_kind")).map_err(credential_error)?;
        ensure!(
            auth_kind.trim() == "agent_key",
            "This operation requires an Agent Key authorized for this app"
        );
        let base = fs::read_to_string(profile.join("base_url"))
            .map_err(credential_error)
            .context("The NyxID profile is missing its deployment URL")?;
        ensure!(
            canonical_base(base.trim())? == self.base,
            "The NyxID profile belongs to a different deployment"
        );
        let file = profile.join("token");
        let meta = file.symlink_metadata().map_err(credential_error)?;
        ensure!(
            meta.is_file()
                && meta.permissions().mode() & 0o077 == 0
                && file.canonicalize().map_err(credential_error)? == file,
            "NyxID credentials must be stored in a private regular file owned by this app"
        );
        let token = fs::read_to_string(file).map_err(credential_error)?;
        checked_token(token.trim())
    }

    pub fn has_local_session(&self) -> bool {
        self.managed_token().is_ok()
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
        models: Option<ModelRequest<'_>>,
        payload: Option<Value>,
    ) -> Result<Value> {
        let url = validate_endpoint(&self.base, endpoint)?;
        let agent = http_agent()?.timeout(Duration::from_secs(20)).build();
        let request = agent
            .request(if payload.is_some() { "POST" } else { "GET" }, &url)
            .set("Accept", "application/json")
            .set("Authorization", &format!("Bearer {}", self.token()?));
        let request = match models {
            Some(ModelRequest::Provider(s)) if s.pin_instance => request.query("_nyxid_via", &s.id),
            Some(ModelRequest::Platform(Some(after))) => request.query("after", after),
            _ => request,
        };
        let reading = payload.is_none();
        let response = match payload {
            Some(json) => request.send_json(json),
            None => request.call(),
        }
        .map_err(|error| match error {
            // A proxied 401/403 can come from the provider even with a valid NyxID session.
            ureq::Error::Status(code @ (401 | 403), _) if matches!(models, Some(ModelRequest::Provider(_))) => {
                anyhow::anyhow!("Model list denied (HTTP {code}). Check the provider key, its group and the Agent Key's access to this connection")
            }
            ureq::Error::Status(401, _) => {
                anyhow::Error::new(SignInRejected)
            }
            ureq::Error::Status(403, _) => {
                anyhow::anyhow!("NyxID denied access (HTTP 403). Check the Agent Key permissions and connection scope")
            }
            ureq::Error::Status(code @ (429 | 500..=599), _) if reading =>
                anyhow::Error::new(TemporaryReadFailure).context(format!("NyxID request failed (HTTP {code})")),
            ureq::Error::Transport(err) if reading =>
                anyhow::Error::new(TemporaryReadFailure).context(format!("NyxID network request failed ({})", err.kind())),
            ureq::Error::Status(code, _) => anyhow::anyhow!("NyxID request failed (HTTP {code})"),
            ureq::Error::Transport(err) => anyhow::anyhow!("NyxID network request failed ({})", err.kind()),
        })?;
        ensure!(
            (200..300).contains(&response.status()),
            "Unexpected NyxID response (HTTP {})",
            response.status()
        );
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(RESPONSE_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= RESPONSE_LIMIT, "NyxID response exceeds 4 MiB");
        serde_json::from_slice(&bytes).context("NyxID returned invalid JSON")
    }

    pub fn check_sign_in(&self) -> Result<()> {
        self.request(&format!("{}/api/v1/keys", self.base), None, None)?;
        Ok(())
    }

    pub fn connect(&self, t: Tool, upstream: Upstream) -> Result<String> {
        Ok(self.connect_link(t, upstream)?.url)
    }

    pub fn connect_link(&self, t: Tool, upstream: Upstream) -> Result<ConnectLink> {
        let response = self.request(
            &format!("{}/api/v1/connect-links", self.base),
            None,
            Some(upstream.connect_payload(t)?),
        )?;
        Ok(ConnectLink {
            url: browser_url(field(&response, "connect_url")?)?.into(),
            id: response["id"].as_str().map(str::to_owned),
        })
    }

    pub fn link_status(&self, id: &str) -> Result<LinkStatus> {
        ensure!(!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
            "Invalid connection request ID");
        let url = format!("{}/api/v1/connect-links/{id}", self.base);
        let body = self.request(&url, None, None)?;
        ensure!(body["id"] == id, "The connection request changed");
        Ok(match field(&body, "status")? {
            "pending" => LinkStatus::Pending,
            "completed" => LinkStatus::Completed(
                body["connected_service"]["id"].as_str().map(str::to_owned)
            ),
            "expired" => LinkStatus::Expired,
            "cancelled" => LinkStatus::Cancelled,
            _ => bail!("Unknown connection request status"),
        })
    }

    pub fn services(&self, tool: Tool, all: bool) -> Result<Vec<Service>> {
        let mut services = self.connections(tool, all, None)?;
        if tool == Tool::Agy {
            services.push(Service::platform(&self.base));
        }
        Ok(services)
    }

    pub fn service(&self, tool: Tool, id: &str) -> Result<Service> {
        if id == PLATFORM_ID {
            ensure!(tool == Tool::Agy, "NyxID Platform is only available for agy");
            return Ok(Service::platform(&self.base));
        }
        self.connections(tool, true, Some(id))?
            .into_iter()
            .next()
            .context("Connection unavailable")
    }

    fn connections(&self, tool: Tool, all: bool, id: Option<&str>) -> Result<Vec<Service>> {
        tool.catalog()?;
        let filter = if all { Discovery::All } else { Discovery::Recommended };
        parse_services(&self.base, tool, &self.keys()?, filter, id)
    }

    fn keys(&self) -> Result<Value> {
        self.request(&format!("{}/api/v1/keys", self.base), None, None)
    }

    pub fn automatic_client(&self, preferred: Tool) -> Result<Tool> {
        preferred.catalog()?;
        let keys = self.keys()?;
        for tool in [preferred, Tool::Codex, Tool::Claude, Tool::Agy] {
            if !parse_services(&self.base, tool, &keys, Discovery::Automatic, None)?.is_empty() {
                return Ok(tool);
            }
        }
        Ok(preferred)
    }

    pub fn automatic(&self, tool: Tool) -> Result<Option<Selection>> {
        self.automatic_for(tool, None)
    }

    pub fn automatic_for(&self, tool: Tool, connected: Option<&str>) -> Result<Option<Selection>> {
        tool.catalog()?;
        let saved = self.settings(tool)?.current.map(|r| r.selection);
        let id = saved.as_ref().map(|s| s.id.as_str()).or(connected);
        let mut services = if id == Some(PLATFORM_ID) {
            vec![self.service(tool, PLATFORM_ID)?]
        } else {
            parse_services(&self.base, tool, &self.keys()?, Discovery::Automatic, id)?
        };
        if let Some(saved) = saved {
            // Manual models may have no catalog. Keep the exact revision, including
            // its label, only while the original instance still has the same route.
            ensure!(
                services.len() == 1 && services[0].endpoint == saved.endpoint
                    && services[0].pin_instance == saved.pin_instance,
                "The saved {} connection is unavailable or has changed. Check it in NyxID or choose a connection in nyx-llm tui",
                tool.label()
            );
            self.selection(&services[0], &saved.model)?;
            return Ok(Some(saved));
        }
        if services.is_empty() {
            return Ok(None);
        }

        services.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        let mut failure = None;
        for service in services {
            match self.provider_models(&service, Some(tool)) {
                Ok(models) => {
                    if let Some(model) = models.into_iter().min() {
                        return self.selection(&service, &model).map(Some);
                    }
                }
                Err(error) if needs_sign_in(&error) => return Err(error),
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        if let Some(error) = failure {
            return Err(error.context("No usable model found. Check the provider's model list and permissions"));
        }
        bail!(
            "No compatible {} connection listed a usable model. Check the provider's model list or choose another connection in nyx-llm tui",
            tool.label()
        )
    }

    pub fn models(&self, service: &mut Service) -> Result<Vec<String>> {
        if service.id == PLATFORM_ID {
            let models = self.platform_models()?;
            service.platform_catalog = Some(models.clone());
            return Ok(models);
        }
        self.provider_models(service, None)
    }

    fn provider_models(&self, service: &Service, automatic: Option<Tool>) -> Result<Vec<String>> {
        if !service.model_list {
            return Ok(Vec::new());
        }
        let body = self.request(
            &format!("{}/models", service.endpoint),
            Some(ModelRequest::Provider(service)),
            None,
        )?;
        let rows = body["data"]
            .as_array()
            .or_else(|| body["models"].as_array())
            .or_else(|| body.as_array())
            .context("The provider returned no model list")?;
        let mut seen = HashSet::new();
        let mut models = Vec::new();
        for row in rows {
            if let Some(id) = row
                .as_str()
                .or_else(|| row["id"].as_str())
                .or_else(|| row["name"].as_str())
            {
                let id = id.strip_prefix("models/").unwrap_or(id).trim();
                if !id.is_empty()
                    && !id.chars().any(char::is_control)
                    && automatic.is_none_or(|tool| compatible_model(tool, row, id))
                    && seen.insert(id)
                {
                    models.push(id.to_owned());
                }
            }
        }
        Ok(models)
    }

    fn platform_models(&self) -> Result<Vec<String>> {
        const MAX_PAGES: usize = 20;
        let endpoint = format!("{}/api/v1/llm/models", self.base);
        let mut models = Vec::new();
        let mut seen = HashSet::new();
        let mut cursors = HashSet::new();
        let mut after = None;
        for _ in 0..MAX_PAGES {
            let page = self.request(&endpoint, Some(ModelRequest::Platform(after.as_deref())), None)?;
            let rows = page["models"].as_array().context("Invalid NyxID platform model list")?;
            for id in rows.iter().filter_map(platform_model_id) {
                if seen.insert(id.to_owned()) {
                    models.push(id.to_owned());
                }
            }
            if page["next_after"].is_null() {
                return Ok(models);
            }
            let cursor = field(&page, "next_after")?;
            ensure!(cursors.insert(cursor.to_owned()), "Repeated NyxID platform model cursor");
            after = Some(cursor.to_owned());
        }
        bail!("NyxID platform model list exceeds {MAX_PAGES} pages")
    }

    pub fn selection(&self, s: &Service, model: &str) -> Result<Selection> {
        let model = model.trim();
        ensure!(
            !model.is_empty() && !model.chars().any(char::is_control),
            "Enter a valid model ID"
        );
        if s.id == PLATFORM_ID {
            ensure!(s.endpoint == platform_endpoint(&self.base), "Reopen the platform model list for this deployment");
            let fresh;
            let catalog = match &s.platform_catalog {
                Some(models) => models,
                None => {
                    fresh = self.platform_models()?;
                    &fresh
                }
            };
            ensure!(
                catalog.iter().any(|id| id == model),
                "Choose a listed NyxID platform model with nyx-llm models agy --service {PLATFORM_ID}"
            );
        }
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

fn platform_model_id(row: &Value) -> Option<&str> {
    let id = row["id"].as_str()?;
    let name = id.strip_prefix("nyxid/")?;
    let capabilities = &row["capabilities"];
    let supports = |field: &str, value: &str| {
        capabilities[field].as_array().is_some_and(|items| items.iter().any(|item| item == value))
    };
    (!name.is_empty()
        && !name.contains(['/', '?', '#'])
        && !name.chars().any(|c| c.is_control() || c.is_whitespace())
        && row["availability"] == "request_dependent"
        && capabilities["tools"] == true
        && supports("protocols", "openai_chat")
        && supports("input_modalities", "text")
        && supports("output_modalities", "text"))
    .then_some(id)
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

fn login_result(output: &Output, pending: Option<&Path>) -> Result<Value> {
    if output.status.success() {
        return serde_json::from_slice(&output.stdout).context("NyxID returned an invalid JSON sign-in response");
    }
    let payload: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    let code = payload["error"]["code"].as_str().unwrap_or("unknown");
    let message = match code {
        "login_denied" => "Device authorization was denied. Start a new sign-in",
        "login_expired" => "The device code has expired. Start a new sign-in",
        "login_already_delivered" => "Authorization was already delivered. Check your sign-in status or sign in again",
        "login_pending" => "Waiting for approval on the NyxID sign-in page",
        "login_rate_limited" => "NyxID is rate limiting sign-in checks. Wait before trying again",
        "login_resume_busy" => "Another process is checking this sign-in request",
        "login_request_not_found" => "The local authorization request is missing. Start a new sign-in",
        "login_code_invalid" => "This authorization was cancelled or is invalid. Start a new sign-in",
        "mfa_step_up_required" => "Complete multifactor authentication on the authorization page, then sign in again",
        "login_destination_mismatch" => "The requested deployment or identity differs from the original authorization",
        "login_unsupported" => "This deployment does not support Agent Key device authorization",
        "login_unavailable" => "NyxID is unavailable. Check your connection and try again",
        "login_storage_failed" => "Could not save the authorization state. Check the app directory",
        _ => "NyxID authorization command failed",
    };
    let detail = format!("{message} ({code}, {})", output.status);
    if let Some(path) = pending {
        // Only a matching exit status and JSON code can change the displayed request.
        match (output.status.code(), code) {
            (Some(10), "login_pending")
            | (Some(14), "login_rate_limited")
            | (Some(15), "login_resume_busy")
            | (Some(19), "login_unavailable") => return Err(SignInPending(detail).into()),
            (Some(12), "login_expired") => {
                remove_file(path)?;
                return Err(SignInExpired.into());
            }
            // InvalidCode can also mean the user cancelled. Never renew it automatically.
            (Some(11), "login_denied")
            | (Some(13), "login_already_delivered")
            | (Some(16), "login_request_not_found")
            | (Some(18), "login_code_invalid")
            | (Some(23), "mfa_step_up_required") => remove_file(path)?,
            _ => {}
        }
    }
    bail!(detail)
}

fn platform_binding(row: &Value) -> bool {
    row["credential_binding"] == "platform"
        || (row["credential_binding"].is_null()
            && row["auto_connected"] == true
            && row["api_key_id"].is_null())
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
    if platform_binding(row) {
        row["platform_key_available"] == true
    } else {
        row["connected"] == true
    }
}

#[derive(PartialEq)]
enum Discovery {
    All,
    Recommended,
    Automatic,
}

fn protocol(tool: Tool) -> &'static str {
    match tool {
        Tool::Codex => "openai_responses",
        Tool::Claude => "anthropic_messages",
        Tool::Agy => "gemini",
        Tool::Nyxid => unreachable!(),
    }
}

fn includes(values: &Value, value: &str) -> bool {
    values == value || values.as_array().is_some_and(|items| items.iter().any(|item| item == value))
}

fn compatible_model(tool: Tool, row: &Value, id: &str) -> bool {
    let caps = &row["capabilities"];
    let methods = &row["supportedGenerationMethods"];
    !id.chars().any(char::is_whitespace)
        && !id.starts_with('-')
        && row["availability"] != "unavailable"
        && row["available"] != false
        && caps["tools"] != false
        && (caps["protocols"].is_null() || includes(&caps["protocols"], protocol(tool)))
        && ["input_modalities", "output_modalities"].iter()
            .all(|key| caps[*key].is_null() || includes(&caps[*key], "text"))
        && (tool != Tool::Agy
            || (!id.contains(['/', '?', '#', ':'])
                && (methods.is_null() || includes(methods, "generateContent"))))
}

fn parse_services(
    base: &str,
    t: Tool,
    body: &Value,
    filter: Discovery,
    id: Option<&str>,
) -> Result<Vec<Service>> {
    let rows = body["keys"]
        .as_array()
        .or_else(|| body.as_array())
        .context("The NyxID response is missing the connection list")?;
    let mut services = Vec::new();
    for row in rows.iter().filter(|row| {
        row["id"] != PLATFORM_ID
            && usable(row)
            && (filter != Discovery::Automatic || !platform_binding(row))
            && (row["service_type"].is_null() || row["service_type"] == "http")
            && id.is_none_or(|id| row["id"] == id)
    }) {
        let inference = &row["inference"];
        let wire = &inference["wire_protocol"];
        let protocols = &inference["wire_protocols"];
        let matches = includes(wire, protocol(t))
            || includes(protocols, protocol(t))
            || (t == Tool::Agy && row["catalog_service_slug"] == "llm-google-ai"
                && (wire.is_null() || wire == "") && protocols.is_null());
        if !matches && filter != Discovery::All {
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
            platform_catalog: None,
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
    fn continue_never_resumes_another_terminals_request() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let nyx = fixture(&dir)?;
        let pending = Challenge {
            request_id: "replacement".into(),
            url: "https://nyx.example/login".into(),
            manual_url: None,
            code: "B-222".into(),
        };
        write(&nyx.pending_path(), &pending)?;
        assert!(nyx.resume(Some("original")).unwrap_err().to_string().contains("request changed"));
        let error = nyx.resume_once("original").unwrap_err();
        assert!(error.to_string().contains("request changed"));
        let error = nyx.renew("original").err().unwrap();
        assert!(error.to_string().contains("request changed"));
        assert_eq!(
            nyx.pending_challenge()?.unwrap().request_id,
            pending.request_id
        );
        Ok(())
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
    fn device_sign_in_accepts_the_issuers_prefilled_or_manual_browser_link() -> Result<()> {
        let manual = "https://accounts.example.test/login";
        let public_code = "ABCD-1234";
        let complete = format!("https://accounts.example.test/approve?user_code={public_code}&key_source=new");
        let mut response = json!({
            "verification_uri": manual,
            "verification_uri_complete": complete,
            "user_code": public_code,
            "request_id": "request",
        });
        let api = "https://api.example.test";
        let accepted = sign_in_challenge(&response, api)?;
        assert_eq!(accepted.url, complete);
        assert_eq!(accepted.manual_url.as_deref(), Some(manual));
        for link in [
            "https://other.example/login?user_code=ABCD-1234",
            "https://accounts.example.test/login?device_code=polling-secret",
            "https://accounts.example.test/login?user_code=different",
        ] {
            response["verification_uri_complete"] = json!(link);
            let fallback = sign_in_challenge(&response, api)?;
            assert_eq!(fallback.url, manual);
            assert!(fallback.manual_url.is_none());
            assert_eq!(fallback.code, public_code);
        }
        response.as_object_mut().unwrap().remove("verification_uri_complete");
        assert_eq!(sign_in_challenge(&response, api)?.url, manual);
        response["verification_uri"] = json!("file:///tmp/approval");
        assert!(sign_in_challenge(&response, api).is_err());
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

    fn discovery_fixture(dir: &TempDir) -> Result<(Nyx, tiny_http::Server)> {
        let server = tiny_http::Server::http("127.0.0.1:0").map_err(std::io::Error::other)?;
        let mut nyx = fixture(dir)?;
        nyx.base = format!("http://{}", server.server_addr());
        let profile = nyx.profile();
        fs::create_dir_all(&profile)?;
        fs::write(profile.join("auth_kind"), "agent_key")?;
        fs::write(profile.join("base_url"), &nyx.base)?;
        fs::write(profile.join("token"), "fixture-key")?;
        fs::set_permissions(profile.join("token"), fs::Permissions::from_mode(0o600))?;
        Ok((nyx, server))
    }

    fn discovery_requests(
        server: &tiny_http::Server,
        replies: &[(&str, u16, Value)],
        run: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for (path, status, body) in replies {
                    let req = server.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
                    assert_eq!(req.method(), &tiny_http::Method::Get);
                    assert_eq!(req.url(), *path);
                    req.respond(tiny_http::Response::from_string(body.to_string())
                        .with_status_code(*status)).unwrap();
                }
            });
            run()
        })
    }

    #[test]
    fn provider_refresh_tracks_only_the_original_form() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (nyx, server) = discovery_fixture(&dir)?;
        let path = "/api/v1/connect-links/link";
        for (status, expected) in [
            ("pending", LinkStatus::Pending),
            ("expired", LinkStatus::Expired),
            ("cancelled", LinkStatus::Cancelled),
            ("completed", LinkStatus::Completed(Some("z".into()))),
        ] {
            let body = json!({"id":"link","status":status,"connected_service":{"id":"z"}});
            discovery_requests(&server, &[(path, 200, body)], || {
                assert_eq!(nyx.link_status("link")?, expected);
                Ok(())
            })?;
        }
        discovery_requests(&server, &[
            (path, 429, json!({})),
            (path, 200, json!({"id":"other","status":"completed"})),
            ("/api/v1/keys", 200, json!([{"id":"a","slug":"other","connected":true,
                "inference":{"wire_protocol":"openai_responses","model_list":true}}])),
        ], || {
            assert!(nyx.link_status("link").unwrap_err().is::<TemporaryReadFailure>());
            assert!(nyx.link_status("link").is_err());
            assert!(nyx.automatic_for(Tool::Codex, Some("z"))?.is_none());
            Ok(())
        })
    }

    #[test]
    fn automatic_client_uses_one_catalog_and_skips_implicit_billing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (nyx, server) = discovery_fixture(&dir)?;
        let multi = json!({"id":"work","slug":"work","connected":true,
            "inference":{"wire_protocol":"openai_responses",
                "wire_protocols":["openai_responses","anthropic_messages"]}});
        let google = json!({"id":"g","slug":"g","connected":true,"catalog_service_slug":"llm-google-ai"});
        let mut platform = multi.clone();
        platform["credential_binding"] = json!("platform");
        platform["platform_key_available"] = json!(true);
        let mut missing = multi.clone();
        missing["credential_missing"] = json!(true);
        for (keys, preferred, expected) in [
            (json!([multi,google]), Tool::Claude, Tool::Claude),
            (json!([multi]), Tool::Agy, Tool::Codex),
            (json!([platform,missing,google]), Tool::Codex, Tool::Agy),
            (json!([platform]), Tool::Claude, Tool::Claude),
        ] {
            discovery_requests(&server, &[("/api/v1/keys", 200, keys)], || {
                assert_eq!(nyx.automatic_client(preferred)?, expected);
                Ok(())
            })?;
        }
        discovery_requests(&server, &[("/api/v1/keys", 200, json!([platform,missing]))], || {
            assert_eq!(nyx.automatic(Tool::Codex)?, None);
            Ok(())
        })
    }

    #[test]
    fn automatic_uses_stable_instance_and_model_order_without_saving() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (nyx, server) = discovery_fixture(&dir)?;
        let row = |id: &str| json!({"id":id,"slug":"shared","connected":true,
            "inference":{"wire_protocol":"openai_responses","model_list":true}});
        for (keys, models) in [
            (json!([row("z"),row("b"),row("a")]), json!(["z",{"id":"b"}])),
            (json!([row("a"),row("b"),row("z")]), json!([{"id":"b"},"z"])),
        ] {
            let mut data = models;
            data.as_array_mut().unwrap().extend([
                json!({"id":"a","availability":"unavailable"}),
                json!({"id":"a","capabilities":{"protocols":["anthropic_messages"]}}),
                json!({"id":"a","capabilities":{"tools":false}}),
                json!("--bad"),
            ]);
            discovery_requests(&server, &[
                ("/api/v1/keys", 200, json!({"keys":keys})),
                ("/api/v1/proxy/s/shared/models?_nyxid_via=a", 403, json!({})),
                ("/api/v1/proxy/s/shared/models?_nyxid_via=b", 200, json!({"data":data})),
            ], || {
                let choice = nyx.automatic(Tool::Codex)?.unwrap();
                assert_eq!((choice.id.as_str(), choice.model.as_str()), ("b", "b"));
                assert!(choice.pin_instance);
                assert!(nyx.settings(Tool::Codex)?.current.is_none());
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn automatic_keeps_saved_claude_without_a_catalog_or_fails_on_a_changed_connection() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (nyx, server) = discovery_fixture(&dir)?;
        let row = json!({"id":"work","slug":"shared","connected":true,
            "inference":{"wire_protocol":"anthropic_messages","model_list":false}});
        let keys = ("/api/v1/keys", 200, json!([row]));
        discovery_requests(&server, std::slice::from_ref(&keys), || {
            let error = nyx.automatic(Tool::Claude).unwrap_err();
            assert!(error.to_string().contains("usable model"));
            Ok(())
        })?;
        let saved = Selection {
            id: "work".into(), name: "Original label".into(), pin_instance: true,
            base: nyx.base.clone(), endpoint: format!("{}/api/v1/proxy/s/shared", nyx.base),
            model: "manual".into(),
        };
        nyx.store.select(Tool::Claude, saved.clone())?;
        let mut other = saved.clone();
        other.base = "https://other.example".into();
        nyx.store.select(Tool::Claude, other)?;
        discovery_requests(&server, &[keys], || {
            assert_eq!(nyx.automatic(Tool::Claude)?, Some(saved.clone()));
            Ok(())
        })?;
        let mut alternate = row.clone();
        alternate["id"] = json!("personal");
        for (field, value) in [
            ("is_active", json!(false)),
            ("inference", json!({"wire_protocol":"openai_responses"})),
            ("slug", json!("different")),
        ] {
            let mut changed = row.clone();
            changed[field] = value;
            discovery_requests(&server, &[("/api/v1/keys", 200, json!([changed, alternate]))], || {
                assert!(nyx.automatic(Tool::Claude).unwrap_err().to_string().contains("saved"));
                assert_eq!(nyx.settings(Tool::Claude)?.current.unwrap().selection, saved);
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn automatic_uses_google_generation_models_and_only_explicit_platform_choices() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (nyx, server) = discovery_fixture(&dir)?;
        let keys = json!([{"id":"own","slug":"g","connected":true,"catalog_service_slug":"llm-google-ai"}]);
        let models = json!({"models":[
            {"name":"models/a","supportedGenerationMethods":["embedContent"]},
            {"name":"models/b","supportedGenerationMethods":["generateContent"]}
        ]});
        discovery_requests(&server, &[
            ("/api/v1/keys", 200, keys),
            ("/api/v1/proxy/s/g/models?_nyxid_via=own", 200, models),
        ], || {
            assert_eq!(nyx.automatic(Tool::Agy)?.unwrap().model, "b");
            Ok(())
        })?;
        let saved = Selection {
            id: PLATFORM_ID.into(), name: "Explicit platform".into(), pin_instance: false,
            base: nyx.base.clone(), endpoint: platform_endpoint(&nyx.base), model: "nyxid/paid".into(),
        };
        nyx.store.select(Tool::Agy, saved.clone())?;
        let page = json!({"models":[{"id":"nyxid/paid","availability":"request_dependent",
            "capabilities":{"tools":true,"protocols":["openai_chat"],
                "input_modalities":["text"],"output_modalities":["text"]}}]});
        discovery_requests(&server, &[("/api/v1/llm/models", 200, page)], || {
            assert_eq!(nyx.automatic(Tool::Agy)?, Some(saved));
            Ok(())
        })
    }

    #[test]
    fn rejected_model_list_does_not_invalidate_the_nyxid_session() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (nyx, server) = discovery_fixture(&dir)?;
        let mut service = Service {
            id: "work".into(),
            name: "Work".into(),
            endpoint: format!("{}/api/v1/proxy/work", nyx.base),
            model_list: true,
            pin_instance: false,
            platform_catalog: None,
        };
        for (code, pin) in [(401, false), (403, true)] {
            service.pin_instance = pin;
            let error = std::thread::scope(|scope| -> Result<_> {
                scope.spawn(|| {
                    let req = server.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
                    assert!(req.url().starts_with("/api/v1/proxy/work/models"));
                    let body = r#"{"error":{"message":"private-provider-data"}}"#;
                    req.respond(tiny_http::Response::from_string(body).with_status_code(code)).unwrap();
                });
                Ok(nyx.models(&mut service).unwrap_err())
            })?;
            assert!(!error.is::<SignInRejected>(), "{error}");
            let message = format!("{error:#}");
            assert!(message.contains(&format!("HTTP {code}")));
            assert!(message.contains("provider"), "{message}");
            assert!(!message.contains("private-provider-data"));
        }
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
        let matches = parse_services(base, Tool::Codex, &json!({"keys":rows}), Discovery::Recommended, None)?;
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].name, "Work · OpenAI");
        assert_eq!(
            matches[1].endpoint,
            "https://nyx.example/api/v1/proxy/personal"
        );
        assert!(matches[0].model_list);
        let mut bad = service;
        bad["proxy_url"] = json!("https://other.example/api/v1/proxy/work/{path}");
        assert!(parse_services(base, Tool::Codex, &json!([bad]), Discovery::Recommended, None).is_err());
        Ok(())
    }

    #[test]
    fn transient_resume_preserves_same_request_and_terminal_resume_clears_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let nyx = fixture(&dir)?;
        let challenge = Challenge {
            manual_url: None,
            request_id: "handle".into(),
            code: "ABCD-1234".into(),
            url: "https://nyx.example/login".into(),
        };
        for (exit, code, retained, retry, renew) in [
            (10, "login_pending", true, true, false),
            (14, "login_rate_limited", true, true, false),
            (15, "login_resume_busy", true, true, false),
            (19, "login_unavailable", true, true, false),
            (17, "login_destination_mismatch", true, false, false),
            (21, "login_storage_failed", true, false, false),
            (11, "login_denied", false, false, false),
            (12, "login_expired", false, false, true),
            (13, "login_already_delivered", false, false, false),
            (16, "login_request_not_found", false, false, false),
            (18, "login_code_invalid", false, false, false),
            (23, "mfa_step_up_required", false, false, false),
            (11, "login_expired", true, false, false),
            (12, "login_pending", true, false, false),
            (0, "login_expired", true, false, false),
            (11, "unrecognized", true, false, false),
        ] {
            write(&nyx.pending_path(), &challenge)?;
            let output = Output {
                status: std::process::ExitStatus::from_raw(exit << 8),
                stdout: serde_json::to_vec(&json!({"error":{"code":code}}))?,
                stderr: vec![],
            };
            let error = nyx.finish_resume(&output).unwrap_err();
            assert_eq!(error.is::<SignInPending>(), retry, "{exit} {code}");
            assert_eq!(error.is::<SignInExpired>(), renew, "{exit} {code}");
            if retry || renew {
                assert!(error.to_string().contains(code), "{error}");
            }
            let stored = read::<Challenge>(&nyx.pending_path())?;
            assert_eq!(
                stored.map(|c| c.request_id),
                retained.then(|| challenge.request_id.clone())
            );
        }
        Ok(())
    }
}
