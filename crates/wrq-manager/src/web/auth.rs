//! OIDC authentication routes and bearer/session middleware for `wrq-manager`.
//!
//! Signs and verifies compact HMAC-SHA256 session cookies and CLI/MCP bearer tokens, runs
//! OAuth2/OIDC Authorization Code + PKCE (`S256`) login flows against any configured provider
//! (Google, GitLab, GitHub, Forgejo, Authentik, etc.), and gates `/api/*` and `/mcp`.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use axum::{
    body::Body,
    http::{header, HeaderMap, Method, StatusCode},
    response::Response,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use wrq_core::{AuthConfig, OidcProviderConfig, UnixMillis};

const SESSION_COOKIE_NAME: &str = "wrq_session";
const PENDING_LOGIN_TTL: Duration = Duration::from_secs(600);
const HMAC_BLOCK_SIZE: usize = 64;

/// Verified identity claims carried by browser session cookies and CLI/MCP bearer tokens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Claims {
    /// Subject identifier from the identity provider.
    pub(crate) sub: String,
    /// Verified email address, if supplied by the identity provider.
    pub(crate) email: Option<String>,
    /// Configured provider name that authenticated this identity.
    pub(crate) provider: String,
    /// Expiration timestamp in Unix seconds.
    pub(crate) exp: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoginMode {
    Browser,
    Cli,
}

#[derive(Clone, Debug)]
struct PendingLogin {
    provider: String,
    code_verifier: String,
    redirect_uri: String,
    mode: LoginMode,
    expires_at: UnixMillis,
}

#[derive(Clone, Debug, Deserialize)]
#[expect(
    clippy::struct_field_names,
    reason = "field names match the OIDC Discovery 1.0 JSON schema"
)]
struct OidcEndpoints {
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    userinfo_endpoint: Option<String>,
}

/// Live coordinator authentication state built from [`AuthConfig`].
pub(crate) struct AuthState {
    config: AuthConfig,
    signing_key: Vec<u8>,
    pending: Mutex<HashMap<String, PendingLogin>>,
    discovery_cache: Mutex<HashMap<String, OidcEndpoints>>,
}

const MAX_PENDING_LOGINS: usize = 1024;

impl AuthState {
    /// Builds [`AuthState`] from `config`, returning `Ok(None)` when authentication is disabled.
    pub(crate) fn from_config(config: Option<AuthConfig>) -> Result<Option<Self>> {
        let Some(config) = config.filter(AuthConfig::is_enabled) else {
            return Ok(None);
        };
        let signing_key = load_signing_key(&config)?;
        Ok(Some(Self {
            config,
            signing_key,
            pending: Mutex::new(HashMap::new()),
            discovery_cache: Mutex::new(HashMap::new()),
        }))
    }

    /// Returns the configured [`AuthConfig`].
    #[must_use]
    pub(crate) fn config(&self) -> &AuthConfig {
        &self.config
    }

    /// Signs `claims` into a compact `<payload_b64>.<sig_b64>` bearer/session token.
    #[must_use]
    pub(crate) fn issue_token(&self, claims: &Claims) -> String {
        let payload = serde_json::to_vec(claims).unwrap_or_default();
        let payload_b64 = URL_SAFE_NO_PAD.encode(&payload);
        let mac = hmac_sha256(&self.signing_key, payload_b64.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(mac);
        format!("{payload_b64}.{sig_b64}")
    }

    /// Verifies a signed token's HMAC signature and expiration timestamp.
    #[must_use]
    pub(crate) fn verify_token(&self, token: &str, now_secs: u64) -> Option<Claims> {
        let (payload_b64, sig_b64) = token.split_once('.')?;
        let sig = URL_SAFE_NO_PAD.decode(sig_b64).ok()?;
        let expected = hmac_sha256(&self.signing_key, payload_b64.as_bytes());
        if sig.len() != expected.len() || !bool::from(sig.ct_eq(&expected)) {
            return None;
        }
        let payload = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
        let claims: Claims = serde_json::from_slice(&payload).ok()?;
        if claims.exp <= now_secs {
            return None;
        }
        Some(claims)
    }

    /// Extracts and verifies [`Claims`] from either `Authorization: Bearer` or `wrq_session` cookie.
    #[must_use]
    pub(crate) fn authenticate_headers(
        &self,
        headers: &HeaderMap,
        now_secs: u64,
    ) -> Option<Claims> {
        if let Some(token) = bearer_token(headers) {
            return self.verify_token(token, now_secs);
        }
        let token = cookie_value(headers, SESSION_COOKIE_NAME)?;
        self.verify_token(token, now_secs)
    }

    fn insert_pending(&self, state: String, login: PendingLogin, now: UnixMillis) -> bool {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.retain(|_, entry| entry.expires_at > now);
        if pending.len() >= MAX_PENDING_LOGINS {
            return false;
        }
        pending.insert(state, login);
        true
    }

    fn take_pending(&self, state: &str, now: UnixMillis) -> Option<PendingLogin> {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = pending.remove(state)?;
        (entry.expires_at > now).then_some(entry)
    }

    fn resolve_endpoints(&self, provider: &OidcProviderConfig) -> Result<OidcEndpoints> {
        if let (Some(auth), Some(token)) = (
            provider.authorization_endpoint.as_ref(),
            provider.token_endpoint.as_ref(),
        ) {
            return Ok(OidcEndpoints {
                authorization_endpoint: auth.clone(),
                token_endpoint: token.clone(),
                userinfo_endpoint: provider.userinfo_endpoint.clone(),
            });
        }
        if let Ok(cache) = self.discovery_cache.lock() {
            if let Some(cached) = cache.get(&provider.name) {
                return Ok(cached.clone());
            }
        }
        let discovery_url = format!(
            "{}/.well-known/openid-configuration",
            provider.issuer.trim_end_matches('/')
        );
        let response = ureq::get(&discovery_url)
            .timeout(std::time::Duration::from_secs(10))
            .call()
            .with_context(|| format!("OIDC discovery request to {discovery_url} failed"))?;
        let body = response
            .into_string()
            .context("failed to read OIDC discovery response")?;
        let mut endpoints: OidcEndpoints =
            serde_json::from_str(&body).context("invalid OIDC discovery JSON")?;
        if let Some(auth) = &provider.authorization_endpoint {
            endpoints.authorization_endpoint.clone_from(auth);
        }
        if let Some(token) = &provider.token_endpoint {
            endpoints.token_endpoint.clone_from(token);
        }
        if let Some(userinfo) = &provider.userinfo_endpoint {
            endpoints.userinfo_endpoint = Some(userinfo.clone());
        }
        if let Ok(mut cache) = self.discovery_cache.lock() {
            cache.insert(provider.name.clone(), endpoints.clone());
        }
        Ok(endpoints)
    }
}

/// Returns `true` when `path` requires authentication under `[auth]`.
#[must_use]
pub(crate) fn requires_auth(path: &str) -> bool {
    path.starts_with("/api/") || path == "/mcp"
}

/// Builds a `401 Unauthorized` response with RFC 9728 `WWW-Authenticate` metadata.
#[must_use]
pub(crate) fn unauthorized_response() -> Response {
    let body = serde_json::json!({ "error": "authentication required" }).to_string();
    Response::builder()
        .status(StatusCode::UNAUTHORIZED)
        .header(header::CONTENT_TYPE, "application/json")
        .header(
            header::WWW_AUTHENTICATE,
            "Bearer resource_metadata=\"/.well-known/oauth-protected-resource\"",
        )
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// Handles `/.well-known/oauth-protected-resource` and `/auth/*` routes.
///
/// Returns `None` for any path that is not an auth route.
pub(crate) fn handle_auth_route(
    method: &Method,
    path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    auth: Option<&AuthState>,
) -> Option<Response> {
    match (method, path) {
        (&Method::GET, "/.well-known/oauth-protected-resource") => {
            Some(protected_resource_metadata(headers, auth))
        }
        (&Method::GET, "/auth/providers") => Some(providers_response(auth)),
        (&Method::GET, "/auth/me") => Some(me_response(headers, auth)),
        (&Method::POST, "/auth/logout") => Some(logout_response()),
        (&Method::GET, "/auth/login") => Some(login_redirect(query, headers, auth)),
        (&Method::GET, "/auth/callback") => Some(login_callback(query, auth)),
        _ => None,
    }
}

fn protected_resource_metadata(headers: &HeaderMap, auth: Option<&AuthState>) -> Response {
    let base = public_base_url(headers, auth.map(AuthState::config));
    let issuers: Vec<&str> = auth.map_or_default(|state| {
        state
            .config
            .providers
            .iter()
            .map(|provider| provider.issuer.as_str())
            .collect()
    });
    json_ok(&serde_json::json!({
        "resource": base,
        "authorization_servers": issuers,
        "bearer_methods_supported": ["header"],
    }))
}

fn providers_response(auth: Option<&AuthState>) -> Response {
    match auth {
        Some(state) => {
            let providers: Vec<&str> = state
                .config
                .providers
                .iter()
                .map(|provider| provider.name.as_str())
                .collect();
            json_ok(&serde_json::json!({
                "enabled": true,
                "providers": providers,
            }))
        }
        None => json_ok(&serde_json::json!({
            "enabled": false,
            "providers": [],
        })),
    }
}

fn me_response(headers: &HeaderMap, auth: Option<&AuthState>) -> Response {
    let Some(state) = auth else {
        return json_ok(&serde_json::json!({
            "enabled": false,
            "authenticated": true,
        }));
    };
    let Some(claims) = state.authenticate_headers(headers, unix_now_secs()) else {
        return unauthorized_response();
    };
    json_ok(&serde_json::json!({
        "enabled": true,
        "authenticated": true,
        "sub": claims.sub,
        "email": claims.email,
        "provider": claims.provider,
    }))
}

fn logout_response() -> Response {
    let body = serde_json::json!({ "ok": true }).to_string();
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(
            header::SET_COOKIE,
            format!("{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0"),
        )
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn login_redirect(query: Option<&str>, headers: &HeaderMap, auth: Option<&AuthState>) -> Response {
    let Some(auth) = auth else {
        return json_error(StatusCode::NOT_FOUND, "authentication is not enabled");
    };
    let params = parse_query(query);
    let provider = match params.get("provider").map(String::as_str) {
        Some(name) => auth.config.provider(name),
        None => auth.config.providers.first(),
    };
    let Some(provider) = provider else {
        return json_error(StatusCode::BAD_REQUEST, "unknown authentication provider");
    };
    let endpoints = match auth.resolve_endpoints(provider) {
        Ok(endpoints) => endpoints,
        Err(error) => {
            return json_error(
                StatusCode::BAD_GATEWAY,
                &format!("OIDC discovery failed: {error}"),
            );
        }
    };
    let mode = if params.get("mode").map(String::as_str) == Some("cli") {
        LoginMode::Cli
    } else {
        LoginMode::Browser
    };
    let state_token = random_token();
    let code_verifier = format!("{}{}", random_token(), random_token());
    let challenge = pkce_s256_challenge(&code_verifier);
    let redirect_uri = format!(
        "{}/auth/callback",
        public_base_url(headers, Some(&auth.config)).trim_end_matches('/')
    );
    let now = pending_login_time(unix_now_secs());
    if !auth.insert_pending(
        state_token.clone(),
        PendingLogin {
            provider: provider.name.clone(),
            code_verifier,
            redirect_uri: redirect_uri.clone(),
            mode,
            expires_at: now.saturating_add(PENDING_LOGIN_TTL),
        },
        now,
    ) {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many pending login attempts",
        );
    }
    let scopes = provider.scopes.join(" ");
    let mut url = match url::Url::parse(&endpoints.authorization_endpoint) {
        Ok(url) => url,
        Err(error) => {
            return json_error(
                StatusCode::BAD_GATEWAY,
                &format!("invalid authorization endpoint: {error}"),
            );
        }
    };
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &provider.client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", &scopes)
        .append_pair("state", &state_token)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");

    Response::builder()
        .status(StatusCode::FOUND)
        .header(header::LOCATION, url.as_str())
        .body(Body::empty())
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn login_callback(query: Option<&str>, auth: Option<&AuthState>) -> Response {
    let Some(auth) = auth else {
        return json_error(StatusCode::NOT_FOUND, "authentication is not enabled");
    };
    let params = parse_query(query);
    if let Some(error) = params.get("error") {
        return json_error(StatusCode::BAD_REQUEST, &format!("login rejected: {error}"));
    }
    let (Some(code), Some(state_token)) = (params.get("code"), params.get("state")) else {
        return json_error(StatusCode::BAD_REQUEST, "missing code or state parameter");
    };
    let now = unix_now_secs();
    let Some(pending) = auth.take_pending(state_token, pending_login_time(now)) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid or expired login state");
    };
    let Some(provider) = auth.config.provider(&pending.provider) else {
        return json_error(StatusCode::BAD_REQUEST, "unknown authentication provider");
    };
    let endpoints = match auth.resolve_endpoints(provider) {
        Ok(endpoints) => endpoints,
        Err(error) => {
            return json_error(
                StatusCode::BAD_GATEWAY,
                &format!("OIDC discovery failed: {error}"),
            );
        }
    };
    let (sub, email) = match exchange_and_fetch_identity(provider, &endpoints, code, &pending, now)
    {
        Ok(identity) => identity,
        Err(error) => {
            return json_error(
                StatusCode::BAD_GATEWAY,
                &format!("identity exchange failed: {error}"),
            );
        }
    };
    if !auth.config.is_identity_allowed(&sub, email.as_deref()) {
        return json_error(
            StatusCode::FORBIDDEN,
            "account is not allowed to access wrq",
        );
    }
    let claims = Claims {
        sub,
        email,
        provider: provider.name.clone(),
        exp: now.saturating_add(auth.config.token_ttl_secs),
    };
    let token = auth.issue_token(&claims);
    match pending.mode {
        LoginMode::Browser => {
            let secure = pending.redirect_uri.starts_with("https://");
            let secure_attr = if secure { "; Secure" } else { "" };
            let cookie = format!(
                "{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}{secure_attr}",
                auth.config.token_ttl_secs
            );
            Response::builder()
                .status(StatusCode::FOUND)
                .header(header::SET_COOKIE, cookie)
                .header(header::LOCATION, "/")
                .body(Body::empty())
                .unwrap_or_else(|_| Response::new(Body::empty()))
        }
        LoginMode::Cli => cli_token_html_response(&token),
    }
}

fn exchange_and_fetch_identity(
    provider: &OidcProviderConfig,
    endpoints: &OidcEndpoints,
    code: &str,
    pending: &PendingLogin,
    now_secs: u64,
) -> Result<(String, Option<String>)> {
    let mut form: Vec<(&str, String)> = vec![
        ("grant_type", "authorization_code".into()),
        ("code", code.into()),
        ("redirect_uri", pending.redirect_uri.clone()),
        ("client_id", provider.client_id.clone()),
        ("code_verifier", pending.code_verifier.clone()),
    ];
    if let Some(secret) = load_optional_secret(
        provider.client_secret_env.as_deref(),
        provider.client_secret_file.as_deref(),
    )? {
        form.push(("client_secret", secret));
    }
    let form_refs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let token_body = ureq::post(&endpoints.token_endpoint)
        .set("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(10))
        .send_form(&form_refs)
        .context("token endpoint request failed")?
        .into_string()
        .context("failed to read token endpoint response")?;
    let token_response: serde_json::Value =
        serde_json::from_str(&token_body).context("invalid token endpoint JSON")?;

    let mut sub = None;
    let mut email = None;
    let mut email_explicitly_unverified = false;
    if let Some(id_token) = token_response
        .get("id_token")
        .and_then(serde_json::Value::as_str)
    {
        if let Some(claims) = decode_jwt_payload(id_token) {
            validate_id_token_claims(&claims, provider, now_secs)?;
            sub = claims
                .get("sub")
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned);
            match claims
                .get("email_verified")
                .and_then(serde_json::Value::as_bool)
            {
                Some(true) => {
                    email = claims
                        .get("email")
                        .and_then(serde_json::Value::as_str)
                        .map(ToOwned::to_owned);
                }
                Some(false) => email_explicitly_unverified = true,
                None => {}
            }
        }
    }

    if (sub.is_none() || (email.is_none() && !email_explicitly_unverified))
        && endpoints.userinfo_endpoint.is_some()
        && token_response
            .get("access_token")
            .and_then(serde_json::Value::as_str)
            .is_some()
    {
        let userinfo_url = endpoints.userinfo_endpoint.as_deref().unwrap_or_default();
        let access_token = token_response
            .get("access_token")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let info_body = ureq::get(userinfo_url)
            .set("Authorization", &format!("Bearer {access_token}"))
            .set("Accept", "application/json")
            .set("User-Agent", "wrq-manager")
            .timeout(std::time::Duration::from_secs(10))
            .call()
            .context("userinfo request failed")?
            .into_string()
            .context("failed to read userinfo response")?;
        let info: serde_json::Value =
            serde_json::from_str(&info_body).context("invalid userinfo JSON")?;
        if sub.is_none() {
            sub = info
                .get("sub")
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned)
                .or_else(|| info.get("id").map(std::string::ToString::to_string));
        }
        if email.is_none()
            && !email_explicitly_unverified
            && info
                .get("email_verified")
                .and_then(serde_json::Value::as_bool)
                != Some(false)
        {
            email = info
                .get("email")
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned);
        }
    }

    let sub = sub.context("identity provider did not return a subject identifier")?;
    Ok((sub, email))
}

fn validate_id_token_claims(
    claims: &serde_json::Value,
    provider: &OidcProviderConfig,
    now_secs: u64,
) -> Result<()> {
    if !provider.issuer.is_empty() {
        let iss = claims
            .get("iss")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        if iss.trim_end_matches('/') != provider.issuer.trim_end_matches('/') {
            anyhow::bail!("id_token issuer mismatch");
        }
    }
    let aud_ok = match claims.get("aud") {
        Some(serde_json::Value::String(s)) => s == &provider.client_id,
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(serde_json::Value::as_str)
            .any(|s| s == provider.client_id),
        _ => false,
    };
    if !aud_ok {
        anyhow::bail!("id_token audience mismatch");
    }
    let exp = claims
        .get("exp")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    if exp <= now_secs {
        anyhow::bail!("id_token expired");
    }
    Ok(())
}

fn decode_jwt_payload(jwt: &str) -> Option<serde_json::Value> {
    let payload_b64 = jwt.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn cli_token_html_response(token: &str) -> Response {
    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>wrq CLI login</title>\
<style>body{{font-family:system-ui,sans-serif;background:#111318;color:#e6e8ec;padding:2rem;max-width:42rem;margin:0 auto}}\
pre{{background:#1c2029;padding:1rem;border-radius:8px;overflow-x:auto;user-select:all;word-break:break-all}}\
button{{background:#3b82f6;color:#fff;border:none;border-radius:6px;padding:.6rem 1.1rem;cursor:pointer;font-size:.95rem}}</style></head>\
<body><h2>wrq CLI token</h2><p>Paste this token into your <code>wrq login</code> prompt:</p>\
<pre id=\"tok\">{token}</pre><button onclick=\"navigator.clipboard.writeText(document.getElementById('tok').textContent)\">Copy token</button>\
</body></html>"
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(html))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn public_base_url(headers: &HeaderMap, config: Option<&AuthConfig>) -> String {
    if let Some(url) = config.and_then(|cfg| cfg.public_url.as_deref()) {
        return url.trim_end_matches('/').to_owned();
    }
    let scheme = match headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
    {
        Some("https") => "https",
        _ => "http",
    };
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .filter(|h| {
            !h.is_empty()
                && h.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']')
                })
        })
        .unwrap_or("localhost:8080");
    format!("{scheme}://{host}")
}

fn load_signing_key(config: &AuthConfig) -> Result<Vec<u8>> {
    if let Some(secret) = load_optional_secret(
        config.session_secret_env.as_deref(),
        config.session_secret_file.as_deref(),
    )? {
        return Ok(Sha256::digest(secret.as_bytes()).to_vec());
    }
    eprintln!(
        "wrq: [auth] has no session_secret_env/session_secret_file; using ephemeral signing key"
    );
    let mut hasher = Sha256::new();
    hasher.update(uuid::Uuid::new_v4().as_bytes());
    hasher.update(uuid::Uuid::new_v4().as_bytes());
    Ok(hasher.finalize().to_vec())
}

fn load_optional_secret(env_name: Option<&str>, file_path: Option<&str>) -> Result<Option<String>> {
    if let Some(var) = env_name {
        if let Ok(value) = std::env::var(var) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Ok(Some(trimmed.to_owned()));
            }
        }
    }
    if let Some(path) = file_path {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read secret file {path}"))?;
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            return Ok(Some(trimmed.to_owned()));
        }
    }
    Ok(None)
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = raw.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then_some(token.trim())
        .filter(|token| !token.is_empty())
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    for value in headers.get_all(header::COOKIE) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let Some((key, val)) = pair.trim().split_once('=') else {
                continue;
            };
            if key.trim() == name && !val.trim().is_empty() {
                return Some(val.trim());
            }
        }
    }
    None
}

fn parse_query(query: Option<&str>) -> HashMap<String, String> {
    query.map_or_else(HashMap::new, |raw| {
        form_urlencoded::parse(raw.as_bytes())
            .into_owned()
            .collect()
    })
}

fn pkce_s256_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn random_token() -> String {
    URL_SAFE_NO_PAD.encode(uuid::Uuid::new_v4().as_bytes())
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut key_block = [0_u8; HMAC_BLOCK_SIZE];
    if key.len() > HMAC_BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        for (dst, src) in key_block.iter_mut().zip(hashed.iter()) {
            *dst = *src;
        }
    } else {
        for (dst, src) in key_block.iter_mut().zip(key.iter()) {
            *dst = *src;
        }
    }
    let mut o_key_pad = [0x5c_u8; HMAC_BLOCK_SIZE];
    let mut i_key_pad = [0x36_u8; HMAC_BLOCK_SIZE];
    for ((o, i), k) in o_key_pad
        .iter_mut()
        .zip(i_key_pad.iter_mut())
        .zip(key_block)
    {
        *o ^= k;
        *i ^= k;
    }
    let mut inner = Sha256::new();
    inner.update(i_key_pad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(o_key_pad);
    outer.update(inner_hash);
    outer.finalize().into()
}

fn pending_login_time(seconds: u64) -> UnixMillis {
    // Pending state historically expires at whole Unix seconds, like session claims.
    UnixMillis::from_millis(seconds.saturating_mul(1000))
}

pub(crate) fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn json_ok(value: &serde_json::Value) -> Response {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn json_error(status: StatusCode, message: &str) -> Response {
    let body = serde_json::json!({ "error": message }).to_string();
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

#[cfg(test)]
#[path = "tests/auth_tests.rs"]
mod tests;
