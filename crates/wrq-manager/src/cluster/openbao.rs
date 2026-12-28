//! Direct OpenBao (HashiCorp Vault-compatible) KV v2 HTTP secret reader.
//!
//! Fetches secrets over HTTP(S) using `ureq` + `rustls` (`GET /v1/<mount>/data/<path>` with
//! `X-Vault-Token`), supporting `BAO_ADDR`/`VAULT_ADDR`, `BAO_TOKEN`/`VAULT_TOKEN`,
//! `BAO_TOKEN_FILE`/`VAULT_TOKEN_FILE`, and optional `BAO_NAMESPACE`/`VAULT_NAMESPACE`.

use anyhow::{anyhow, bail, ensure, Context, Result};
use std::fs;
use std::time::Duration;

/// Parsed OpenBao KV v2 secret reference: `<mount>/<path>[#<field>]`.
///
/// When `#<field>` is omitted, the field defaults to `"token"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenBaoSpec {
    /// KV v2 mount name (e.g. `"secret"`).
    pub mount: String,
    /// Secret path inside the mount (e.g. `"wrq/runner"`).
    pub path: String,
    /// Key inside `.data.data` (default `"token"`).
    pub field: String,
}

impl OpenBaoSpec {
    /// Parse `<mount>/<path>[#<field>]` into an [`OpenBaoSpec`].
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim().trim_start_matches('/');
        let (full_path, field) = match trimmed.split_once('#') {
            Some((p, f)) => {
                let f = f.trim();
                ensure!(!f.is_empty(), "OpenBao secret field after `#` is empty");
                (p.trim(), f.to_owned())
            }
            None => (trimmed, "token".to_owned()),
        };
        let (mount, path) = full_path
            .split_once('/')
            .ok_or_else(|| anyhow!("OpenBao spec `{raw}` must be `<mount>/<path>[#<field>]`"))?;
        let mount = mount.trim();
        let path = path.trim().trim_start_matches('/');
        ensure!(!mount.is_empty(), "OpenBao spec `{raw}` has empty mount");
        ensure!(!path.is_empty(), "OpenBao spec `{raw}` has empty path");
        Ok(Self {
            mount: mount.to_owned(),
            path: path.to_owned(),
            field,
        })
    }
}

/// Synchronous OpenBao KV v2 HTTP client.
#[derive(Clone, Debug)]
pub struct OpenBaoClient {
    addr: String,
    token: String,
    namespace: Option<String>,
}

impl OpenBaoClient {
    /// Create a client from explicit OpenBao address, token, and optional namespace.
    pub fn new(
        addr: impl Into<String>,
        token: impl Into<String>,
        namespace: Option<String>,
    ) -> Result<Self> {
        let addr = addr.into().trim().trim_end_matches('/').to_owned();
        let token = token.into().trim().to_owned();
        ensure!(!addr.is_empty(), "OpenBao address must not be empty");
        ensure!(!token.is_empty(), "OpenBao token must not be empty");
        Ok(Self {
            addr,
            token,
            namespace: namespace.filter(|ns| !ns.trim().is_empty()),
        })
    }

    /// Build a client from standard OpenBao/Vault environment variables:
    /// `BAO_ADDR` / `VAULT_ADDR`, `BAO_TOKEN` / `VAULT_TOKEN` (or `BAO_TOKEN_FILE` /
    /// `VAULT_TOKEN_FILE`), and optional `BAO_NAMESPACE` / `VAULT_NAMESPACE`.
    pub fn from_env() -> Result<Self> {
        Self::from_env_with(|key| std::env::var(key).ok())
    }

    /// Build a client using a custom environment-variable lookup function.
    pub fn from_env_with(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let addr = get("BAO_ADDR")
            .or_else(|| get("VAULT_ADDR"))
            .ok_or_else(|| anyhow!("OpenBao requires BAO_ADDR or VAULT_ADDR"))?;
        let token = if let Some(tok) = get("BAO_TOKEN").or_else(|| get("VAULT_TOKEN")) {
            tok
        } else if let Some(path) = get("BAO_TOKEN_FILE").or_else(|| get("VAULT_TOKEN_FILE")) {
            fs::read_to_string(&path)
                .with_context(|| format!("read OpenBao token file `{path}`"))?
        } else {
            bail!("OpenBao requires BAO_TOKEN, VAULT_TOKEN, BAO_TOKEN_FILE, or VAULT_TOKEN_FILE");
        };
        let namespace = get("BAO_NAMESPACE").or_else(|| get("VAULT_NAMESPACE"));
        Self::new(addr, token, namespace)
    }

    /// Fetch a string secret field from OpenBao KV v2 (`GET /v1/<mount>/data/<path>`).
    pub fn fetch_kv2(&self, spec: &OpenBaoSpec) -> Result<String> {
        let url = format!("{}/v1/{}/data/{}", self.addr, spec.mount, spec.path);
        let agent = crate::http_tls::agent_builder()
            .timeout_connect(Duration::from_secs(5))
            .timeout_read(Duration::from_secs(10))
            .build();
        let mut req = agent.get(&url).set("X-Vault-Token", &self.token);
        if let Some(ns) = &self.namespace {
            req = req.set("X-Vault-Namespace", ns);
        }
        let body = match req.call() {
            Ok(resp) => resp
                .into_string()
                .context("read OpenBao HTTP response body")?,
            Err(ureq::Error::Status(code, resp)) => {
                let text = resp.into_string().unwrap_or_default();
                bail!(
                    "OpenBao HTTP {code} fetching `{}/{}`: {}",
                    spec.mount,
                    spec.path,
                    text.trim()
                )
            }
            Err(ureq::Error::Transport(err)) => {
                bail!(
                    "OpenBao transport error fetching `{}/{}`: {err}",
                    spec.mount,
                    spec.path
                )
            }
        };
        let parsed: serde_json::Value =
            serde_json::from_str(&body).context("parse OpenBao KV v2 JSON response")?;
        let value = parsed
            .get("data")
            .and_then(|d| d.get("data"))
            .and_then(|d| d.get(&spec.field))
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                anyhow!(
                    "OpenBao secret `{}/{}` missing string field `{}`",
                    spec.mount,
                    spec.path,
                    spec.field
                )
            })?;
        let trimmed = value.trim();
        ensure!(
            !trimmed.is_empty(),
            "OpenBao secret `{}/{}#{}` is empty",
            spec.mount,
            spec.path,
            spec.field
        );
        Ok(trimmed.to_owned())
    }
}

/// Fetch an OpenBao KV v2 secret specified as `<mount>/<path>[#<field>]` using environment
/// variables (`BAO_ADDR`/`VAULT_ADDR`, `BAO_TOKEN`/`VAULT_TOKEN`/`BAO_TOKEN_FILE`).
pub fn fetch_kv2_from_env(spec_str: &str) -> Result<String> {
    fetch_kv2_with_env(spec_str, |key| std::env::var(key).ok())
}

/// Fetch an OpenBao KV v2 secret using a custom environment-variable lookup function.
pub fn fetch_kv2_with_env(spec_str: &str, get: impl Fn(&str) -> Option<String>) -> Result<String> {
    let spec = OpenBaoSpec::parse(spec_str)?;
    let client = OpenBaoClient::from_env_with(get)?;
    client.fetch_kv2(&spec)
}
