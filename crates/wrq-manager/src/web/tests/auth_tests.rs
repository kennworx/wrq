use super::*;
use axum::http::HeaderValue;
use wrq_runner::test_http::{TestHttpServer, TestResponse};

#[test]
fn pending_login_expires_at_the_exact_whole_second() {
    let auth = AuthState::from_config(Some(sample_config("http://127.0.0.1:9")))
        .unwrap()
        .unwrap();
    let issued_at = pending_login_time(10);
    let pending = PendingLogin {
        provider: "mock".to_owned(),
        code_verifier: "verifier".to_owned(),
        redirect_uri: "http://localhost/auth/callback".to_owned(),
        mode: LoginMode::Browser,
        expires_at: issued_at.saturating_add(PENDING_LOGIN_TTL),
    };
    assert!(auth.insert_pending("live".to_owned(), pending.clone(), issued_at));
    assert!(auth.insert_pending("expired".to_owned(), pending, issued_at));
    assert!(auth.take_pending("live", pending_login_time(609)).is_some());
    assert!(auth
        .take_pending("expired", pending_login_time(610))
        .is_none());
}

fn sample_config(issuer: &str) -> AuthConfig {
    AuthConfig {
        providers: vec![OidcProviderConfig {
            name: "mock".into(),
            issuer: issuer.into(),
            client_id: "wrq-client".into(),
            client_secret_env: None,
            client_secret_file: None,
            scopes: vec!["openid".into(), "email".into()],
            authorization_endpoint: None,
            token_endpoint: None,
            userinfo_endpoint: None,
        }],
        allowed_emails: vec!["alice@example.com".into()],
        allowed_domains: Vec::new(),
        allowed_subjects: Vec::new(),
        session_secret_env: None,
        session_secret_file: None,
        public_url: Some("https://wrq.example.com".into()),
        token_ttl_secs: 3600,
    }
}

#[test]
fn token_round_trip_and_tamper_and_expiry_checks() {
    let auth = AuthState::from_config(Some(sample_config("https://idp.example.com")))
        .unwrap()
        .unwrap();
    let claims = Claims {
        sub: "user-1".into(),
        email: Some("alice@example.com".into()),
        provider: "mock".into(),
        exp: 2000,
    };
    let token = auth.issue_token(&claims);
    assert_eq!(auth.verify_token(&token, 1500), Some(claims.clone()));
    assert_eq!(auth.verify_token(&token, 2000), None);
    assert_eq!(auth.verify_token(&format!("{token}x"), 1500), None);

    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    assert_eq!(
        auth.authenticate_headers(&headers, 1500),
        Some(claims.clone())
    );

    let mut cookie_headers = HeaderMap::new();
    cookie_headers.insert(
        header::COOKIE,
        HeaderValue::from_str(&format!("other=1; {SESSION_COOKIE_NAME}={token}")).unwrap(),
    );
    assert_eq!(
        auth.authenticate_headers(&cookie_headers, 1500),
        Some(claims)
    );
}

#[test]
fn auth_routes_report_providers_metadata_me_and_logout() {
    let auth = AuthState::from_config(Some(sample_config("https://idp.example.com")))
        .unwrap()
        .unwrap();
    let headers = HeaderMap::new();

    let meta = handle_auth_route(
        &Method::GET,
        "/.well-known/oauth-protected-resource",
        None,
        &headers,
        Some(&auth),
    )
    .unwrap();
    assert_eq!(meta.status(), StatusCode::OK);

    let providers =
        handle_auth_route(&Method::GET, "/auth/providers", None, &headers, Some(&auth)).unwrap();
    assert_eq!(providers.status(), StatusCode::OK);

    let me_unauth =
        handle_auth_route(&Method::GET, "/auth/me", None, &headers, Some(&auth)).unwrap();
    assert_eq!(me_unauth.status(), StatusCode::UNAUTHORIZED);
    assert!(me_unauth.headers().contains_key(header::WWW_AUTHENTICATE));

    let token = auth.issue_token(&Claims {
        sub: "u1".into(),
        email: Some("alice@example.com".into()),
        provider: "mock".into(),
        exp: unix_now_secs() + 3600,
    });
    let mut authed_headers = HeaderMap::new();
    authed_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    let me_ok =
        handle_auth_route(&Method::GET, "/auth/me", None, &authed_headers, Some(&auth)).unwrap();
    assert_eq!(me_ok.status(), StatusCode::OK);

    let logout =
        handle_auth_route(&Method::POST, "/auth/logout", None, &headers, Some(&auth)).unwrap();
    assert_eq!(logout.status(), StatusCode::OK);
    let set_cookie = logout
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(set_cookie.contains("Max-Age=0"));
}

#[test]
fn oidc_pkce_login_and_callback_flow_for_browser_and_cli() {
    let idp = TestHttpServer::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", idp.server_addr());
    let base_for_thread = base.clone();

    let idp_thread = std::thread::spawn(move || {
        // 1. OIDC discovery
        let req = idp.recv().unwrap();
        assert_eq!(req.url(), "/.well-known/openid-configuration");
        let discovery = serde_json::json!({
            "authorization_endpoint": format!("{base_for_thread}/authorize"),
            "token_endpoint": format!("{base_for_thread}/token"),
            "userinfo_endpoint": format!("{base_for_thread}/userinfo"),
        })
        .to_string();
        req.respond(TestResponse::from_string(discovery).with_status_code(200))
            .unwrap();

        // 2. Token exchange (browser login)
        let req = idp.recv().unwrap();
        assert_eq!(req.url(), "/token");
        let id_payload = URL_SAFE_NO_PAD.encode(
            serde_json::json!({
                "iss": base_for_thread,
                "aud": "wrq-client",
                "exp": unix_now_secs() + 3600,
                "sub": "sub-alice",
                "email": "alice@example.com",
                "email_verified": true,
            })
            .to_string(),
        );
        let token_body = serde_json::json!({
            "access_token": "at-1",
            "id_token": format!("hdr.{id_payload}.sig"),
        })
        .to_string();
        req.respond(TestResponse::from_string(token_body).with_status_code(200))
            .unwrap();

        // 3. Token exchange (CLI login)
        let req = idp.recv().unwrap();
        assert_eq!(req.url(), "/token");
        let token_body = serde_json::json!({
            "access_token": "at-2",
            "id_token": format!("hdr.{id_payload}.sig"),
        })
        .to_string();
        req.respond(TestResponse::from_string(token_body).with_status_code(200))
            .unwrap();
    });

    let auth = AuthState::from_config(Some(sample_config(&base)))
        .unwrap()
        .unwrap();
    let headers = HeaderMap::new();

    // Browser mode
    let login = handle_auth_route(
        &Method::GET,
        "/auth/login",
        Some("provider=mock"),
        &headers,
        Some(&auth),
    )
    .unwrap();
    assert_eq!(login.status(), StatusCode::FOUND);
    let location = login
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    let redirect_url = url::Url::parse(location).unwrap();
    let state = redirect_url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap();

    let cb = handle_auth_route(
        &Method::GET,
        "/auth/callback",
        Some(&format!("code=abc&state={state}")),
        &headers,
        Some(&auth),
    )
    .unwrap();
    assert_eq!(cb.status(), StatusCode::FOUND);
    assert_eq!(cb.headers().get(header::LOCATION).unwrap(), "/");
    let cookie = cb
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(cookie.contains("wrq_session="));
    assert!(cookie.contains("HttpOnly"));
    assert!(cookie.contains("Secure"));

    // CLI mode
    let cli_login = handle_auth_route(
        &Method::GET,
        "/auth/login",
        Some("provider=mock&mode=cli"),
        &headers,
        Some(&auth),
    )
    .unwrap();
    assert_eq!(cli_login.status(), StatusCode::FOUND);
    let cli_loc = cli_login
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    let cli_state = url::Url::parse(cli_loc)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap();
    let cli_cb = handle_auth_route(
        &Method::GET,
        "/auth/callback",
        Some(&format!("code=xyz&state={cli_state}")),
        &headers,
        Some(&auth),
    )
    .unwrap();
    assert_eq!(cli_cb.status(), StatusCode::OK);
    assert!(cli_cb
        .headers()
        .get(header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("text/html"));

    idp_thread.join().unwrap();
}

#[test]
fn oidc_callback_rejects_disallowed_identity_uses_userinfo_and_handles_errors() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let session_secret = dir.path().join("session.secret");
    let client_secret = dir.path().join("client.secret");
    std::fs::write(&session_secret, "super-secret-session-key\n").unwrap();
    std::fs::write(&client_secret, "super-secret-client-key\n").unwrap();

    let idp = TestHttpServer::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", idp.server_addr());
    let idp_thread = std::thread::spawn(move || {
        // Token exchange returns access_token only (no id_token), forcing userinfo fallback
        let req = idp.recv().unwrap();
        assert_eq!(req.url(), "/token");
        req.respond(
            TestResponse::from_string(r#"{"access_token":"at-userinfo"}"#).with_status_code(200),
        )
        .unwrap();

        // Userinfo returns disallowed email
        let req = idp.recv().unwrap();
        assert_eq!(req.url(), "/userinfo");
        req.respond(
            TestResponse::from_string(r#"{"sub":"sub-mallory","email":"mallory@evil.org"}"#)
                .with_status_code(200),
        )
        .unwrap();
    });

    let mut cfg = sample_config(&base);
    cfg.session_secret_file = Some(session_secret.to_string_lossy().into_owned());
    cfg.providers[0].client_secret_file = Some(client_secret.to_string_lossy().into_owned());
    cfg.providers[0].authorization_endpoint = Some(format!("{base}/authorize"));
    cfg.providers[0].token_endpoint = Some(format!("{base}/token"));
    cfg.providers[0].userinfo_endpoint = Some(format!("{base}/userinfo"));
    let auth = AuthState::from_config(Some(cfg)).unwrap().unwrap();
    let headers = HeaderMap::new();

    // Disabled auth cases
    assert_eq!(
        handle_auth_route(&Method::GET, "/auth/login", None, &headers, None)
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        handle_auth_route(&Method::GET, "/auth/callback", None, &headers, None)
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        handle_auth_route(&Method::GET, "/auth/providers", None, &headers, None)
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        handle_auth_route(&Method::GET, "/auth/me", None, &headers, None)
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Bad provider & bad callback params
    assert_eq!(
        handle_auth_route(
            &Method::GET,
            "/auth/login",
            Some("provider=nope"),
            &headers,
            Some(&auth),
        )
        .unwrap()
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        handle_auth_route(
            &Method::GET,
            "/auth/callback",
            Some("error=access_denied"),
            &headers,
            Some(&auth),
        )
        .unwrap()
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        handle_auth_route(&Method::GET, "/auth/callback", None, &headers, Some(&auth))
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        handle_auth_route(
            &Method::GET,
            "/auth/callback",
            Some("code=x&state=unknown"),
            &headers,
            Some(&auth),
        )
        .unwrap()
        .status(),
        StatusCode::BAD_REQUEST
    );

    // Start login, then finish callback with disallowed userinfo -> 403 Forbidden
    let login =
        handle_auth_route(&Method::GET, "/auth/login", None, &headers, Some(&auth)).unwrap();
    let loc = login
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    let state = url::Url::parse(loc)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap();
    let cb = handle_auth_route(
        &Method::GET,
        "/auth/callback",
        Some(&format!("code=abc&state={state}")),
        &headers,
        Some(&auth),
    )
    .unwrap();
    assert_eq!(cb.status(), StatusCode::FORBIDDEN);
    idp_thread.join().unwrap();
}

// r[verify mcp.access]
#[test]
fn http_server_middleware_gates_api_and_mcp_with_bearer_and_cookie() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let secret_file = dir.path().join("hmac.key");
    std::fs::write(&secret_file, "integration-test-hmac-secret").unwrap();

    let mut cfg = sample_config("https://idp.example.com");
    cfg.session_secret_file = Some(secret_file.to_string_lossy().into_owned());
    let signer = AuthState::from_config(Some(cfg.clone())).unwrap().unwrap();
    let token = signer.issue_token(&Claims {
        sub: "alice".into(),
        email: Some("alice@example.com".into()),
        provider: "mock".into(),
        exp: unix_now_secs() + 3600,
    });

    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", dir.path(), "fixture")
        .unwrap()
        .with_auth(Some(cfg))
        .unwrap();
    http.poll(&mut coordinator).unwrap();
    let addr = http.address();

    // Public auth discovery routes work without credentials
    let prov = ureq::get(&format!("http://{addr}/auth/providers"))
        .call()
        .unwrap();
    assert_eq!(prov.status(), 200);
    let meta = ureq::get(&format!(
        "http://{addr}/.well-known/oauth-protected-resource"
    ))
    .call()
    .unwrap();
    assert_eq!(meta.status(), 200);

    // /api/* and /mcp reject unauthenticated requests with 401 + WWW-Authenticate
    let api_unauth = ureq::get(&format!("http://{addr}/api/v1/status")).call();
    match api_unauth {
        Err(ureq::Error::Status(401, resp)) => {
            assert!(resp.header("www-authenticate").is_some());
        }
        other => panic!("expected 401 for /api/v1/status, got {other:?}"),
    }
    let mcp_unauth = ureq::post(&format!("http://{addr}/mcp"))
        .set("Content-Type", "application/json")
        .send_string(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#);
    assert!(matches!(mcp_unauth, Err(ureq::Error::Status(401, _))));

    // /mcp succeeds with Bearer token
    let mcp_ok = ureq::post(&format!("http://{addr}/mcp"))
        .set("Authorization", &format!("Bearer {token}"))
        .set("Content-Type", "application/json")
        .send_string(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
        .unwrap();
    assert_eq!(mcp_ok.status(), 200);

    // /mcp read tool (wrq_hosts) routes through the coordinator fallback, not 404
    let mcp_hosts = ureq::post(&format!("http://{addr}/mcp"))
        .set("Authorization", &format!("Bearer {token}"))
        .set("Content-Type", "application/json")
        .send_string(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"wrq_hosts","arguments":{}}}"#,
        )
        .unwrap();
    assert_eq!(mcp_hosts.status(), 200);
    let hosts_body: serde_json::Value =
        serde_json::from_str(&mcp_hosts.into_string().unwrap()).unwrap();
    assert!(
        hosts_body["result"]["isError"] != serde_json::json!(true),
        "wrq_hosts failed: {hosts_body}"
    );

    // /mcp succeeds with wrq_session cookie
    let mcp_cookie = ureq::post(&format!("http://{addr}/mcp"))
        .set("Cookie", &format!("{SESSION_COOKIE_NAME}={token}"))
        .set("Content-Type", "application/json")
        .send_string(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#)
        .unwrap();
    assert_eq!(mcp_cookie.status(), 200);
}

#[test]
fn auth_helpers_cover_public_base_url_secrets_cookies_and_hmac() {
    let mut headers = HeaderMap::new();
    assert_eq!(public_base_url(&headers, None), "http://localhost:8080");
    headers.insert("x-forwarded-proto", "https".parse().unwrap());
    headers.insert(header::HOST, "wrq.example.com".parse().unwrap());
    assert_eq!(public_base_url(&headers, None), "https://wrq.example.com");

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let empty_file = dir.path().join("empty.secret");
    std::fs::write(&empty_file, "   \n").unwrap();
    assert_eq!(
        load_optional_secret(
            Some("WRQ_TEST_NONEXISTENT_SECRET_VAR"),
            Some(&empty_file.to_string_lossy())
        )
        .unwrap(),
        None
    );
    assert!(load_optional_secret(None, Some("/nonexistent/secret/path")).is_err());
    assert!(load_optional_secret(Some("PATH"), None).unwrap().is_some());

    // Long HMAC key (> 64 bytes) exercises key hashing branch in hmac_sha256.
    let long_key = vec![b'k'; 80];
    assert_eq!(hmac_sha256(&long_key, b"msg").len(), 32);

    // cookie_value with non-utf8, malformed pair, multiple cookies & missing cookie
    let mut ch = HeaderMap::new();
    ch.append(
        header::COOKIE,
        axum::http::HeaderValue::from_bytes(b"\xff").unwrap(),
    );
    ch.append(
        header::COOKIE,
        "malformed; a=1; wrq_session=tok123; b=2".parse().unwrap(),
    );
    assert_eq!(cookie_value(&ch, "wrq_session"), Some("tok123"));
    assert_eq!(cookie_value(&ch, "missing"), None);

    // login_redirect with invalid authorization_endpoint -> 502, and insert_pending prunes expired
    let mut cfg = sample_config("http://127.0.0.1:9");
    cfg.providers[0].authorization_endpoint = Some("://bad-url".to_owned());
    cfg.providers[0].token_endpoint = Some("http://127.0.0.1:9/token".to_owned());
    let auth = AuthState::from_config(Some(cfg)).unwrap().unwrap();
    auth.insert_pending(
        "old".to_owned(),
        PendingLogin {
            provider: "mock".to_owned(),
            code_verifier: "v".to_owned(),
            redirect_uri: "http://localhost/auth/callback".to_owned(),
            mode: LoginMode::Browser,
            expires_at: pending_login_time(1),
        },
        pending_login_time(0),
    );
    let bad = handle_auth_route(&Method::GET, "/auth/login", None, &headers, Some(&auth)).unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_GATEWAY);

    // login_callback with unknown provider -> 400
    let pending_now = pending_login_time(unix_now_secs());
    auth.insert_pending(
        "ghost-state".to_owned(),
        PendingLogin {
            provider: "ghost".to_owned(),
            code_verifier: "v".to_owned(),
            redirect_uri: "http://localhost/auth/callback".to_owned(),
            mode: LoginMode::Browser,
            expires_at: pending_now.saturating_add(Duration::from_secs(60)),
        },
        pending_now,
    );
    let ghost = handle_auth_route(
        &Method::GET,
        "/auth/callback",
        Some("code=c&state=ghost-state"),
        &headers,
        Some(&auth),
    )
    .unwrap();
    assert_eq!(ghost.status(), StatusCode::BAD_REQUEST);

    // login_callback with failing OIDC discovery -> 502
    let mut disc_cfg = sample_config("http://127.0.0.1:9");
    disc_cfg.providers[0].authorization_endpoint = None;
    disc_cfg.providers[0].token_endpoint = None;
    let disc_auth = AuthState::from_config(Some(disc_cfg)).unwrap().unwrap();
    disc_auth.insert_pending(
        "disc-state".to_owned(),
        PendingLogin {
            provider: "mock".to_owned(),
            code_verifier: "v".to_owned(),
            redirect_uri: "http://localhost/auth/callback".to_owned(),
            mode: LoginMode::Browser,
            expires_at: pending_now.saturating_add(Duration::from_secs(60)),
        },
        pending_now,
    );
    let disc_fail = handle_auth_route(
        &Method::GET,
        "/auth/callback",
        Some("code=c&state=disc-state"),
        &headers,
        Some(&disc_auth),
    )
    .unwrap();
    assert_eq!(disc_fail.status(), StatusCode::BAD_GATEWAY);

    // validate_id_token_claims: issuer, audience (string & array), expiry
    let cfg = sample_config("https://idp.example.com");
    let provider = &cfg.providers[0];
    let now = 1_000_000;
    assert!(validate_id_token_claims(
        &serde_json::json!({"iss": "https://idp.example.com/", "aud": ["other", "wrq-client"], "exp": now + 60}),
        provider,
        now,
    )
    .is_ok());
    assert!(validate_id_token_claims(
        &serde_json::json!({"iss": "https://evil.example.com", "aud": "wrq-client", "exp": now + 60}),
        provider,
        now,
    )
    .is_err());
    assert!(validate_id_token_claims(
        &serde_json::json!({"iss": "https://idp.example.com", "aud": "wrong-client", "exp": now + 60}),
        provider,
        now,
    )
    .is_err());
    assert!(validate_id_token_claims(
        &serde_json::json!({"iss": "https://idp.example.com", "aud": 123, "exp": now + 60}),
        provider,
        now,
    )
    .is_err());
    assert!(validate_id_token_claims(
        &serde_json::json!({"iss": "https://idp.example.com", "aud": "wrq-client", "exp": now}),
        provider,
        now,
    )
    .is_err());

    // public_base_url rejects invalid Host / non-https X-Forwarded-Proto
    let mut bad_headers = HeaderMap::new();
    bad_headers.insert("x-forwarded-proto", "javascript".parse().unwrap());
    bad_headers.insert(header::HOST, "evil.com/path".parse().unwrap());
    assert_eq!(public_base_url(&bad_headers, None), "http://localhost:8080");
    let mut ok_headers = HeaderMap::new();
    ok_headers.insert("x-forwarded-proto", "https".parse().unwrap());
    ok_headers.insert(header::HOST, "wrq.example.com:8443".parse().unwrap());
    assert_eq!(
        public_base_url(&ok_headers, None),
        "https://wrq.example.com:8443"
    );

    // insert_pending enforces MAX_PENDING_LOGINS cap
    let capped_auth = AuthState::from_config(Some(cfg)).unwrap().unwrap();
    let pending_now = pending_login_time(now);
    let expires_at = pending_now.saturating_add(Duration::from_secs(60));
    for i in 0..MAX_PENDING_LOGINS {
        assert!(capped_auth.insert_pending(
            format!("s-{i}"),
            PendingLogin {
                provider: "mock".to_owned(),
                code_verifier: "v".to_owned(),
                redirect_uri: "https://wrq.example.com/auth/callback".to_owned(),
                mode: LoginMode::Browser,
                expires_at,
            },
            pending_now,
        ));
    }
    assert!(!capped_auth.insert_pending(
        "overflow".to_owned(),
        PendingLogin {
            provider: "mock".to_owned(),
            code_verifier: "v".to_owned(),
            redirect_uri: "https://wrq.example.com/auth/callback".to_owned(),
            mode: LoginMode::Browser,
            expires_at,
        },
        pending_now,
    ));
}
