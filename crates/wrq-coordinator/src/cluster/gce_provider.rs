//! Google Compute Engine Managed Instance Group (MIG) backend for [`CloudProvider`].
//!
//! Authenticates with a secret-mounted service account `credentials_file` (RS256 OAuth2 JWT bearer
//! flow), scales out via `resize`, deletes named instances via `deleteInstances`, and lists MIGs.

use crate::{
    cloud_provider::{
        validate_resource_segment, CloudInstance, CloudInstanceStatus, CloudProvider,
    },
    pool_config::ElasticGroupConfig,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use ring::{rand::SystemRandom, rsa::KeyPair as RsaKeyPair, signature::RSA_PKCS1_SHA256};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

/// Default Google Compute Engine v1 API base URL.
pub const DEFAULT_GCE_API_BASE: &str = "https://compute.googleapis.com/compute/v1";
/// Default Google OAuth2 token endpoint.
pub const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const GCE_COMPUTE_SCOPE: &str = "https://www.googleapis.com/auth/compute";
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const TOKEN_REFRESH_MARGIN: Duration = Duration::from_secs(60);
const JWT_LIFETIME_SECS: u64 = 3600;
const MAX_LIST_PAGES: usize = 50;
const MAX_TOKEN_RESPONSE_BYTES: u64 = 64 * 1024;
const MAX_LIST_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct ServiceAccountKey {
    client_email: String,
    private_key: String,
    token_uri: Option<String>,
}

struct CachedAccessToken {
    token: String,
    expires_at: Instant,
}

/// Google Compute Engine MIG cloud provider backed by a service account `credentials_file`.
pub struct GceProvider {
    api_base: String,
    agent: ureq::Agent,
    tokens: Mutex<BTreeMap<PathBuf, CachedAccessToken>>,
}

impl GceProvider {
    /// Create a live GCE provider targeting [`DEFAULT_GCE_API_BASE`].
    #[must_use]
    pub fn new() -> Self {
        Self::with_api_base(DEFAULT_GCE_API_BASE)
    }

    /// Create a GCE provider targeting a custom API base URL (for tests against a local fake HTTP
    /// server).
    #[must_use]
    pub fn with_api_base(api_base: impl Into<String>) -> Self {
        Self {
            api_base: api_base.into().trim_end_matches('/').to_owned(),
            agent: crate::http_tls::agent_builder()
                .redirects(0)
                .timeout(HTTP_TIMEOUT)
                .build(),
            tokens: Mutex::new(BTreeMap::new()),
        }
    }

    fn access_token(&self, group: &ElasticGroupConfig, force_refresh: bool) -> Result<String> {
        let creds_path = group.credentials_file.as_deref().with_context(|| {
            format!(
                "elastic group {:?} requires credentials_file for GCE provider",
                group.name
            )
        })?;
        let now_mono = Instant::now();
        if !force_refresh {
            let guard = self
                .tokens
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(cached) = guard.get(creds_path) {
                if now_mono + TOKEN_REFRESH_MARGIN < cached.expires_at {
                    return Ok(cached.token.clone());
                }
            }
        }
        let fetched =
            self.fetch_access_token(creds_path, crate::enrollment::now_unix_secs(), now_mono)?;
        let token = fetched.token.clone();
        self.tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(creds_path.to_path_buf(), fetched);
        Ok(token)
    }

    fn invalidate_token(&self, group: &ElasticGroupConfig) {
        if let Some(creds_path) = group.credentials_file.as_deref() {
            self.tokens
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(creds_path);
        }
    }

    fn send_authed_once(
        &self,
        url: &str,
        token: &str,
        body: Option<&str>,
    ) -> std::result::Result<ureq::Response, ureq::Error> {
        let req = self
            .agent
            .post(url)
            .set("Authorization", &format!("Bearer {token}"));
        match body {
            Some(json) => req
                .set("Content-Type", "application/json")
                .send_string(json),
            None => req.send_bytes(&[]),
        }
    }

    fn post_authed(
        &self,
        group: &ElasticGroupConfig,
        url: &str,
        body: Option<&str>,
        operation: &str,
    ) -> Result<ureq::Response> {
        let token = self.access_token(group, false)?;
        match self.send_authed_once(url, &token, body) {
            Ok(resp) => Ok(resp),
            Err(ureq::Error::Status(401, _)) => {
                self.invalidate_token(group);
                let fresh = self.access_token(group, true)?;
                self.send_authed_once(url, &fresh, body)
                    .map_err(|err| sanitize_ureq_error(operation, err))
            }
            Err(err) => Err(sanitize_ureq_error(operation, err)),
        }
    }

    fn fetch_access_token(
        &self,
        creds_path: &Path,
        now_secs: u64,
        now_mono: Instant,
    ) -> Result<CachedAccessToken> {
        let raw = fs::read_to_string(creds_path)
            .with_context(|| format!("read GCE credentials file {}", creds_path.display()))?;
        let key: ServiceAccountKey = serde_json::from_str(&raw)
            .map_err(|_| anyhow!("parse GCE service account credentials JSON"))?;
        ensure!(
            !key.client_email.trim().is_empty(),
            "GCE service account credentials missing client_email"
        );
        let token_uri = key
            .token_uri
            .as_deref()
            .map(str::trim)
            .filter(|uri| !uri.is_empty())
            .unwrap_or(DEFAULT_TOKEN_URI);
        let assertion = build_oauth_jwt(&key.client_email, &key.private_key, token_uri, now_secs)?;
        let form = form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer")
            .append_pair("assertion", &assertion)
            .finish();
        let response = self
            .agent
            .post(token_uri)
            .set("Content-Type", "application/x-www-form-urlencoded")
            .send_string(&form)
            .map_err(|err| sanitize_ureq_error("GCE OAuth2 token exchange", err))?;
        let parsed: TokenResponse =
            serde_json::from_reader(response.into_reader().take(MAX_TOKEN_RESPONSE_BYTES))
                .map_err(|_| anyhow!("parse GCE OAuth2 token response"))?;
        ensure!(
            !parsed.access_token.is_empty(),
            "GCE OAuth2 token response contained empty access_token"
        );
        let ttl = parsed
            .expires_in
            .unwrap_or(JWT_LIFETIME_SECS)
            .min(JWT_LIFETIME_SECS);
        Ok(CachedAccessToken {
            token: parsed.access_token,
            expires_at: now_mono + Duration::from_secs(ttl),
        })
    }

    fn mig_base_url(&self, group: &ElasticGroupConfig) -> Result<String> {
        validate_resource_segment("project", &group.project)?;
        validate_resource_segment("zone", &group.zone)?;
        validate_resource_segment("instance_group", &group.instance_group)?;
        Ok(format!(
            "{}/projects/{}/zones/{}/instanceGroupManagers/{}",
            self.api_base, group.project, group.zone, group.instance_group
        ))
    }
}

impl Default for GceProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CloudProvider for GceProvider {
    fn list(&self, group: &ElasticGroupConfig) -> Result<Vec<CloudInstance>> {
        let base = self.mig_base_url(group)?;
        let mut out = Vec::new();
        let mut page_token: Option<String> = None;

        for _ in 0..MAX_LIST_PAGES {
            let url = match &page_token {
                Some(pt) => {
                    let query = form_urlencoded::Serializer::new(String::new())
                        .append_pair("pageToken", pt)
                        .finish();
                    format!("{base}/listManagedInstances?{query}")
                }
                None => format!("{base}/listManagedInstances"),
            };
            let response = self.post_authed(group, &url, None, "GCE listManagedInstances")?;
            let page: ListManagedInstancesResponse =
                serde_json::from_reader(response.into_reader().take(MAX_LIST_RESPONSE_BYTES))
                    .context("parse GCE listManagedInstances response")?;
            for item in page.managed_instances {
                if let Some(instance) = parse_managed_instance(&item) {
                    out.push(instance);
                }
            }
            match page.next_page_token {
                Some(next) if !next.is_empty() => page_token = Some(next),
                _ => return Ok(out),
            }
        }
        bail!("GCE listManagedInstances exceeded {MAX_LIST_PAGES} pages");
    }

    fn create(&self, group: &ElasticGroupConfig, desired_size: u32) -> Result<()> {
        ensure!(
            desired_size <= group.max_hosts,
            "requested GCE MIG size {desired_size} exceeds group {:?} max_hosts ({})",
            group.name,
            group.max_hosts
        );
        let base = self.mig_base_url(group)?;
        let url = format!("{base}/resize?size={desired_size}");
        let _response = self.post_authed(group, &url, None, "GCE instanceGroupManagers.resize")?;
        Ok(())
    }

    fn delete(&self, group: &ElasticGroupConfig, instances: &[String]) -> Result<()> {
        if instances.is_empty() {
            return Ok(());
        }
        let base = self.mig_base_url(group)?;
        let mut refs = Vec::with_capacity(instances.len());
        for name in instances {
            validate_resource_segment("instance", name)?;
            refs.push(format!("zones/{}/instances/{name}", group.zone));
        }
        let url = format!("{base}/deleteInstances");
        let body = serde_json::to_string(&DeleteInstancesRequest { instances: refs })
            .context("serialize GCE deleteInstances request")?;
        let _response = self.post_authed(
            group,
            &url,
            Some(&body),
            "GCE instanceGroupManagers.deleteInstances",
        )?;
        Ok(())
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListManagedInstancesResponse {
    #[serde(default)]
    managed_instances: Vec<ManagedInstanceItem>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagedInstanceItem {
    #[serde(default)]
    instance: String,
    #[serde(default)]
    instance_status: String,
    #[serde(default)]
    current_action: String,
}

#[derive(Serialize)]
struct DeleteInstancesRequest {
    instances: Vec<String>,
}

#[derive(Serialize)]
struct OAuthJwtHeader<'a> {
    alg: &'a str,
    typ: &'a str,
}

#[derive(Serialize)]
struct OAuthJwtClaims<'a> {
    iss: &'a str,
    scope: &'a str,
    aud: &'a str,
    iat: u64,
    exp: u64,
}

fn parse_managed_instance(item: &ManagedInstanceItem) -> Option<CloudInstance> {
    let name = item.instance.rsplit('/').next()?.trim();
    if name.is_empty() {
        return None;
    }
    let status = map_gce_status(&item.current_action, &item.instance_status);
    Some(CloudInstance {
        name: name.to_owned(),
        status,
    })
}

fn map_gce_status(current_action: &str, instance_status: &str) -> CloudInstanceStatus {
    match current_action {
        "DELETING" | "ABANDONING" => CloudInstanceStatus::Deleting,
        "CREATING" | "RECREATING" | "CREATING_WITHOUT_RETRIES" => CloudInstanceStatus::Booting,
        _ => match instance_status {
            "PROVISIONING" | "STAGING" => CloudInstanceStatus::Booting,
            "RUNNING" => CloudInstanceStatus::Running,
            "STOPPING" | "SUSPENDING" => CloudInstanceStatus::Stopping,
            "STOPPED" | "SUSPENDED" | "TERMINATED" => CloudInstanceStatus::Terminated,
            _ => CloudInstanceStatus::Unknown,
        },
    }
}

fn build_oauth_jwt(
    client_email: &str,
    private_key_pem: &str,
    token_uri: &str,
    now_secs: u64,
) -> Result<String> {
    let der = decode_pkcs8_pem(private_key_pem)?;
    let key_pair =
        RsaKeyPair::from_pkcs8(&der).map_err(|_| anyhow!("invalid PKCS#8 RSA private key"))?;
    let header_json = serde_json::to_vec(&OAuthJwtHeader {
        alg: "RS256",
        typ: "JWT",
    })
    .context("encode OAuth JWT header")?;
    let claims_json = serde_json::to_vec(&OAuthJwtClaims {
        iss: client_email,
        scope: GCE_COMPUTE_SCOPE,
        aud: token_uri,
        iat: now_secs,
        exp: now_secs.saturating_add(JWT_LIFETIME_SECS),
    })
    .context("encode OAuth JWT claims")?;
    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(&header_json),
        URL_SAFE_NO_PAD.encode(&claims_json)
    );
    let mut signature = vec![0u8; key_pair.public().modulus_len()];
    key_pair
        .sign(
            &RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            signing_input.as_bytes(),
            &mut signature,
        )
        .map_err(|_| anyhow!("sign OAuth JWT assertion"))?;
    Ok(format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(&signature)
    ))
}

fn decode_pkcs8_pem(pem: &str) -> Result<Vec<u8>> {
    const BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
    const END: &str = "-----END PRIVATE KEY-----";
    let start = pem
        .find(BEGIN)
        .ok_or_else(|| anyhow!("GCE private_key is missing PKCS#8 PEM header"))?
        + BEGIN.len();
    let rest = pem
        .get(start..)
        .ok_or_else(|| anyhow!("GCE private_key PEM slice out of bounds"))?;
    let end = rest
        .find(END)
        .ok_or_else(|| anyhow!("GCE private_key is missing PKCS#8 PEM footer"))?;
    let inner = rest
        .get(..end)
        .ok_or_else(|| anyhow!("GCE private_key PEM footer slice out of bounds"))?;
    let b64: String = inner.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    STANDARD
        .decode(&b64)
        .map_err(|_| anyhow!("GCE private_key PEM base64 decode failed"))
}

fn sanitize_ureq_error(operation: &str, err: ureq::Error) -> anyhow::Error {
    match err {
        ureq::Error::Status(code, _resp) => anyhow!("{operation} failed with HTTP {code}"),
        ureq::Error::Transport(transport) => {
            anyhow!("{operation} transport error ({:?})", transport.kind())
        }
    }
}
