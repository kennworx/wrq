//! OIDC authentication configuration (`[auth]` in `host.toml`).
//!
//! Declares one or more OIDC providers (Google, GitLab, GitHub, Forgejo, Authentik, etc.),
//! identity allowlists (`allowed_emails`, `allowed_domains`, `allowed_subjects`), and
//! signing key sources for browser session cookies and CLI/MCP bearer tokens.

use serde::{Deserialize, Serialize};

/// Coordinator HTTP & MCP authentication configuration (`[auth]` in `host.toml`).
///
/// Omitting `[auth]` leaves the LAN API open (intended for local development and tests).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthConfig {
    /// Configured OIDC / `OAuth2` identity providers (e.g. Google, GitLab, GitHub, Authentik).
    pub providers: Vec<OidcProviderConfig>,
    /// Allowed verified email addresses (case-insensitive). Empty means any email if other allowlists match.
    pub allowed_emails: Vec<String>,
    /// Allowed verified email domains (e.g. `"example.com"`, case-insensitive).
    pub allowed_domains: Vec<String>,
    /// Allowed OIDC subject identifiers (`sub` claims).
    pub allowed_subjects: Vec<String>,
    /// Environment variable holding the HMAC secret for signing session cookies and CLI tokens.
    pub session_secret_env: Option<String>,
    /// Path to a file holding the HMAC secret for signing session cookies and CLI tokens.
    pub session_secret_file: Option<String>,
    /// Public base URL of the coordinator (used to build OIDC `redirect_uri`, e.g. `https://wrq.example.com`).
    pub public_url: Option<String>,
    /// Token lifetime in seconds for CLI/MCP tokens and browser sessions (default 30 days).
    #[serde(default = "default_token_ttl_secs")]
    pub token_ttl_secs: u64,
}

const fn default_token_ttl_secs() -> u64 {
    30 * 24 * 60 * 60
}

/// One OIDC / `OAuth2` identity provider entry (`[[auth.providers]]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcProviderConfig {
    /// Short provider identifier used in `/auth/login?provider=<name>` (e.g. `"google"`, `"github"`, `"gitlab"`).
    pub name: String,
    /// OIDC issuer URL (e.g. `"https://accounts.google.com"`). Used for `/.well-known/openid-configuration` discovery.
    pub issuer: String,
    /// `OAuth2` client ID registered with the provider.
    pub client_id: String,
    /// Environment variable holding the `OAuth2` client secret.
    #[serde(default)]
    pub client_secret_env: Option<String>,
    /// Path to a file holding the `OAuth2` client secret.
    #[serde(default)]
    pub client_secret_file: Option<String>,
    /// Optional OAuth scopes (defaults to `["openid", "email", "profile"]`).
    #[serde(default = "default_scopes")]
    pub scopes: Vec<String>,
    /// Optional override for the authorization endpoint (for non-OIDC `OAuth2` providers like GitHub).
    #[serde(default)]
    pub authorization_endpoint: Option<String>,
    /// Optional override for the token endpoint.
    #[serde(default)]
    pub token_endpoint: Option<String>,
    /// Optional override for the userinfo endpoint.
    #[serde(default)]
    pub userinfo_endpoint: Option<String>,
}

fn default_scopes() -> Vec<String> {
    vec!["openid".into(), "email".into(), "profile".into()]
}

impl AuthConfig {
    /// Returns `true` when at least one provider is configured.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        !self.providers.is_empty()
    }

    /// Looks up a configured provider by name (case-insensitive).
    #[must_use]
    pub fn provider(&self, name: &str) -> Option<&OidcProviderConfig> {
        self.providers
            .iter()
            .find(|provider| provider.name.eq_ignore_ascii_case(name))
    }

    /// Checks whether a verified identity (`sub`, optional `email`) satisfies the configured allowlists.
    ///
    /// If all allowlists (`allowed_emails`, `allowed_domains`, `allowed_subjects`) are empty,
    /// access is denied by default (fail-closed).
    #[must_use]
    pub fn is_identity_allowed(&self, sub: &str, email: Option<&str>) -> bool {
        if self.allowed_emails.is_empty()
            && self.allowed_domains.is_empty()
            && self.allowed_subjects.is_empty()
        {
            return false;
        }
        if self.allowed_subjects.iter().any(|allowed| allowed == sub) {
            return true;
        }
        if let Some(email) = email {
            let email_lower = email.trim().to_ascii_lowercase();
            if self
                .allowed_emails
                .iter()
                .any(|allowed| allowed.trim().to_ascii_lowercase() == email_lower)
            {
                return true;
            }
            if let Some((_, domain)) = email_lower.rsplit_once('@') {
                if self
                    .allowed_domains
                    .iter()
                    .any(|allowed| allowed.trim().to_ascii_lowercase() == domain)
                {
                    return true;
                }
            }
        }
        false
    }
}

#[cfg(test)]
#[path = "tests/auth_config_tests.rs"]
mod tests;
