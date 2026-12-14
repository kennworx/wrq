use super::*;

#[test]
fn auth_config_allowlist_is_fail_closed_and_matches_email_domain_subject() {
    let empty = AuthConfig::default();
    assert!(!empty.is_enabled());
    assert!(!empty.is_identity_allowed("sub-1", Some("alice@example.com")));

    let cfg = AuthConfig {
        providers: vec![OidcProviderConfig {
            name: "google".into(),
            issuer: "https://accounts.google.com".into(),
            client_id: "cid".into(),
            client_secret_env: Some("GOOGLE_SECRET".into()),
            client_secret_file: None,
            scopes: vec!["openid".into(), "email".into()],
            authorization_endpoint: None,
            token_endpoint: None,
            userinfo_endpoint: None,
        }],
        allowed_emails: vec!["Alice@Example.com".into()],
        allowed_domains: vec!["corp.io".into()],
        allowed_subjects: vec!["sub-admin".into()],
        session_secret_env: None,
        session_secret_file: None,
        public_url: Some("https://wrq.example.com".into()),
        token_ttl_secs: 3600,
    };
    assert!(cfg.is_enabled());
    assert!(cfg.provider("GOOGLE").is_some());
    assert!(cfg.provider("github").is_none());
    assert!(cfg.is_identity_allowed("any", Some("alice@example.com")));
    assert!(cfg.is_identity_allowed("any", Some("bob@CORP.IO")));
    assert!(cfg.is_identity_allowed("sub-admin", None));
    assert!(!cfg.is_identity_allowed("other", Some("bob@other.org")));
}

#[test]
fn host_config_parses_auth_section_and_omits_it_from_json() {
    let toml = r#"
[cpus]
tla = [0, 1]
general = [2, 3]

[memory]
total = "16GiB"
reserve = "2GiB"

[auth]
allowed_domains = ["example.com"]
public_url = "https://wrq.example.com"
session_secret_env = "WRQ_SESSION_SECRET"

[[auth.providers]]
name = "google"
issuer = "https://accounts.google.com"
client_id = "google-client-id"
client_secret_env = "GOOGLE_CLIENT_SECRET"
"#;
    let config = crate::HostConfig::parse(toml).unwrap();
    let auth = config.auth.as_ref().expect("auth config parsed");
    assert!(auth.is_enabled());
    assert_eq!(auth.providers.len(), 1);
    assert_eq!(auth.providers[0].name, "google");
    assert_eq!(auth.providers[0].scopes, vec!["openid", "email", "profile"]);
    assert!(auth.is_identity_allowed("sub", Some("dev@example.com")));

    let serialized = serde_json::to_value(&config).unwrap();
    assert!(
        serialized.get("auth").is_none(),
        "auth config must not be serialized onto /api/v1/config"
    );
}
