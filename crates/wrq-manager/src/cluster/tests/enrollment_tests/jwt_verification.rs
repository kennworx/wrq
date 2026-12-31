// r[verify cluster.runner-enrollment]
#[test]
fn gce_jwt_verifier_checks_signature_claims_and_jwks_http_cache() {
    let verifier = GceJwtVerifier::with_static_jwks(&test_jwks_json("k1")).unwrap();
    let now = 2_000_000_000u64;
    let aud = "coord-endpoint-id";
    let valid = sign_test_jwt(
        "RS256",
        "k1",
        aud,
        now + 300,
        now,
        "my-proj",
        "europe-west4-a",
        "wrq-vm-1",
    );
    let inst = verifier.verify(&valid, aud, now).unwrap();
    assert_eq!(
        inst,
        VerifiedInstance {
            provider: "gce".into(),
            project_id: "my-proj".into(),
            zone: "europe-west4-a".into(),
            instance_name: "wrq-vm-1".into(),
        }
    );

    // Expired, future iat, wrong aud, bad alg, missing kid, unknown kid, malformed, tampered, empty claim.
    let expired = sign_test_jwt(
        "RS256",
        "k1",
        aud,
        now - 1,
        now - 10,
        "my-proj",
        "europe-west4-a",
        "wrq-vm-1",
    );
    assert!(verifier.verify(&expired, aud, now).is_err());

    let future_iat = sign_test_jwt(
        "RS256",
        "k1",
        aud,
        now + 600,
        now + 120,
        "my-proj",
        "europe-west4-a",
        "wrq-vm-1",
    );
    assert!(verifier.verify(&future_iat, aud, now).is_err());

    assert!(verifier.verify(&valid, "other-aud", now).is_err());
    let wrong_alg = sign_test_jwt(
        "HS256",
        "k1",
        aud,
        now + 300,
        now,
        "my-proj",
        "europe-west4-a",
        "wrq-vm-1",
    );
    assert!(verifier.verify(&wrong_alg, aud, now).is_err());

    let no_kid = sign_test_jwt(
        "RS256",
        "",
        aud,
        now + 300,
        now,
        "my-proj",
        "europe-west4-a",
        "wrq-vm-1",
    );
    assert!(verifier.verify(&no_kid, aud, now).is_err());

    let unknown_kid = sign_test_jwt(
        "RS256",
        "k999",
        aud,
        now + 300,
        now,
        "my-proj",
        "europe-west4-a",
        "wrq-vm-1",
    );
    assert!(verifier.verify(&unknown_kid, aud, now).is_err());
    assert!(verifier.verify("only.two", aud, now).is_err());

    let mut tampered = valid.clone();
    tampered.push('A');
    assert!(verifier.verify(&tampered, aud, now).is_err());

    let empty_ce = sign_test_jwt(
        "RS256",
        "k1",
        aud,
        now + 300,
        now,
        "",
        "europe-west4-a",
        "wrq-vm-1",
    );
    assert!(verifier.verify(&empty_ce, aud, now).is_err());

    let wrong_iss = sign_test_jwt_with_iss(
        "RS256",
        "k1",
        "https://evil.example.com",
        aud,
        now + 300,
        now,
        "my-proj",
        "europe-west4-a",
        "wrq-vm-1",
    );
    assert!(verifier.verify(&wrong_iss, aud, now).is_err());

    assert!(GceJwtVerifier::with_static_jwks("{\"keys\":[]}").is_err());
    assert!(GceJwtVerifier::with_static_jwks(
        r#"{"keys":[{"kid":"k1","kty":"RSA","n":"!!!bad","e":"AQAB"}]}"#
    )
    .is_err());
    assert!(GceJwtVerifier::with_static_jwks(
        r#"{"keys":[{"kid":"k1","kty":"RSA","n":"AQAB","e":"!!!bad"}]}"#
    )
    .is_err());

    // Local HTTP JWKS server exercises live fetch + cache hit + unknown-kid refresh.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let body = test_jwks_json("k1");
    let srv = std::thread::spawn(move || {
        for _ in 0..2 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    let http_verifier = GceJwtVerifier::with_jwks_url(format!("http://{addr}/certs"));
    assert_eq!(
        http_verifier
            .verify(&valid, aud, now)
            .unwrap()
            .instance_name,
        "wrq-vm-1"
    );
    // Second verify hits the cache; unknown kid triggers a refresh and fails cleanly.
    assert_eq!(
        http_verifier
            .verify(&valid, aud, now)
            .unwrap()
            .instance_name,
        "wrq-vm-1"
    );
    assert!(http_verifier.verify(&unknown_kid, aud, now).is_err());
    srv.join().unwrap();

    // Default constructor builds cleanly without network I/O.
    let _ = GceJwtVerifier::default();
}
