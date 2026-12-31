use crate::openbao::{OpenBaoClient, OpenBaoSpec};
use std::sync::{Arc, Mutex};

// r[verify cluster.runner-token]
#[test]
fn openbao_spec_parses_mount_path_and_optional_field() {
    let default_field = OpenBaoSpec::parse("secret/wrq/runner").unwrap();
    assert_eq!(default_field.mount, "secret");
    assert_eq!(default_field.path, "wrq/runner");
    assert_eq!(default_field.field, "token");

    let custom_field = OpenBaoSpec::parse("/kv/infra/wrq#quic_secret").unwrap();
    assert_eq!(custom_field.mount, "kv");
    assert_eq!(custom_field.path, "infra/wrq");
    assert_eq!(custom_field.field, "quic_secret");

    assert!(OpenBaoSpec::parse("no-slash").is_err());
    assert!(OpenBaoSpec::parse("secret/").is_err());
    assert!(OpenBaoSpec::parse("secret/wrq#").is_err());
}

// r[verify cluster.runner-token]
#[test]
fn openbao_client_fetches_kv2_secret_and_handles_errors() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();
    let seen_headers: Arc<Mutex<Vec<(String, Option<String>, Option<String>)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let seen_bg = Arc::clone(&seen_headers);

    let handle = std::thread::spawn(move || {
        for _ in 0..5 {
            let req = server.recv().unwrap();
            let url = req.url().to_owned();
            let tok = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("X-Vault-Token"))
                .map(|h| h.value.as_str().to_owned());
            let ns = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("X-Vault-Namespace"))
                .map(|h| h.value.as_str().to_owned());
            seen_bg.lock().unwrap().push((url.clone(), tok, ns));
            if url == "/v1/secret/data/wrq/runner" {
                req.respond(wrq_runner::test_http::Response::from_string(
                    r#"{"data":{"data":{"token":"  bao-quic-secret  ","empty":"   "}}}"#,
                ))
                .unwrap();
            } else {
                req.respond(
                    wrq_runner::test_http::Response::from_string("permission denied")
                        .with_status_code(403),
                )
                .unwrap();
            }
        }
    });

    assert!(OpenBaoClient::new("", "tok", None).is_err());
    assert!(OpenBaoClient::new("http://127.0.0.1:8200", "", None).is_err());

    let client =
        OpenBaoClient::new(format!("http://{addr}"), "root-tok", Some("ops".into())).unwrap();

    // 1. Valid secret read.
    let secret = client
        .fetch_kv2(&OpenBaoSpec::parse("secret/wrq/runner").unwrap())
        .unwrap();
    assert_eq!(secret, "bao-quic-secret");

    // 2. Empty field rejected.
    assert!(client
        .fetch_kv2(&OpenBaoSpec::parse("secret/wrq/runner#empty").unwrap())
        .is_err());

    // 3. Missing field rejected.
    assert!(client
        .fetch_kv2(&OpenBaoSpec::parse("secret/wrq/runner#missing").unwrap())
        .is_err());

    // 4. HTTP 403 error surfaced.
    assert!(client
        .fetch_kv2(&OpenBaoSpec::parse("secret/forbidden/path").unwrap())
        .is_err());

    // 5. fetch_kv2_with_env end-to-end against mock server.
    let via_env = crate::openbao::fetch_kv2_with_env("secret/wrq/runner", |k| match k {
        "BAO_ADDR" => Some(format!("http://{addr}")),
        "BAO_TOKEN" => Some("root-tok".into()),
        _ => None,
    })
    .unwrap();
    assert_eq!(via_env, "bao-quic-secret");

    handle.join().unwrap();

    let headers = seen_headers.lock().unwrap();
    assert_eq!(headers.len(), 5);
    assert_eq!(headers[0].0, "/v1/secret/data/wrq/runner");
    assert_eq!(headers[0].1.as_deref(), Some("root-tok"));
    assert_eq!(headers[0].2.as_deref(), Some("ops"));

    // Transport error on closed port.
    let closed = OpenBaoClient::new("http://127.0.0.1:1", "tok", None).unwrap();
    assert!(closed
        .fetch_kv2(&OpenBaoSpec::parse("secret/wrq/runner").unwrap())
        .is_err());

    // Environment lookup paths (direct token, token file, missing addr/token).
    let dir = tempfile::tempdir().unwrap();
    let tok_file = dir.path().join("bao-token");
    std::fs::write(&tok_file, "file-tok\n").unwrap();
    let from_file = OpenBaoClient::from_env_with(|k| match k {
        "BAO_ADDR" => Some(format!("http://{addr}")),
        "BAO_TOKEN_FILE" => Some(tok_file.to_string_lossy().into_owned()),
        _ => None,
    });
    assert!(from_file.is_ok());
    let from_tok = OpenBaoClient::from_env_with(|k| match k {
        "VAULT_ADDR" => Some(format!("http://{addr}")),
        "VAULT_TOKEN" => Some("direct-tok".into()),
        "VAULT_NAMESPACE" => Some("ns".into()),
        _ => None,
    });
    assert!(from_tok.is_ok());
    assert!(OpenBaoClient::from_env_with(|_| None).is_err());
    assert!(
        OpenBaoClient::from_env_with(|k| (k == "BAO_ADDR").then(|| "http://x".into())).is_err()
    );
    let _ = OpenBaoClient::from_env();
    let _ = crate::openbao::fetch_kv2_from_env("secret/wrq/runner");
}
