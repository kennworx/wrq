use crate::{
    enrollment::{
        now_unix_secs, EnrolledHosts, EnrollmentAuthority, EnrollmentVerifier, GceJwtVerifier,
        VerifiedInstance,
    },
    pool_config::load_configured_pool,
    pool_service::sync_registered_runners,
    runner_iroh::IrohRunnerClient,
    runner_quic::{Hello, QuicRunnerHub, CAP_EXEC_V1, CAP_TELEMETRY_V1, PROTOCOL_VERSION},
    runner_transport::Runners,
    Coordinator, IrohRelayConfig, SqliteStore,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use iroh_base::SecretKey;
use ring::{rand::SystemRandom, rsa::KeyPair as RsaKeyPair, signature::RSA_PKCS1_SHA256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    net::TcpListener,
    sync::Arc,
    time::Duration,
};
use tempfile::TempDir;

// Test-only RSA-2048 PKCS#8 private key and matching JWK components (never used in production).
const TEST_RSA_PKCS8_B64: &str = concat!(
    "MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQCf9wlc/PR58v+TJSumPjn6xhosuvrNZOpqxBw+w9wa",
    "59t6AMJEgrhzU1N4vv7jxum4F/2pGqmI1A6Dj2WPjDGafou2OLd9eG3P0sE+LC02rrr2QovQua+7SFF2qLoozmE36FN0",
    "6oigf9jrcK3Z/5p/iLfu/O7OEZDNcNuV6UBnnQPdxy8DJD3pG0Lz2abNOP+30fWzkOYg7eY66IsZsnDYINSDumzWvZVM",
    "BceqHClsjJuWW8Wp1TQDYgkIsrWcked76q8NEU4pDhswbiFrMZ3bt2LxNToFpleBxL2aFqdnj8DohysyO9ecwhNv3F+U",
    "ARvYM31GissftFFY+FbHX6yxAgMBAAECggEAHp/iEkQYPt+TZ9WKK3/GxFiYSr96RAfBrDKC0M5Y7Wq9lTgfeRPIocWO",
    "WbPBIxTiCl1HchA5bElixPOXRznZBkGbWEW39USwy0SHO/KjrlAZ2YsIbuuZteJkvDGVwDmwmY44Kg47nXSUcBCoq+9Y",
    "Ifnn8tBIHLn2raohU+wtqRgzsadB7qphD27qzYXic39IVgJa4NGnjHFBMje9btarjWXDSu87uK5IHO7RABZ7QLX7hyJl",
    "wNuuKlOIF8Z2XlTW0qyIlf43DnpM6ks5EZPDXGJGkJdOXLrJGe2K8LX1J1YcIKWK9ja36VOJuJyllHqgARV80PO5V/+I",
    "ZzgqtTdH1QKBgQDgG6/Cv0EfVpvOp+25kYHj99PYQVcD7oAjtrF/AjweRbIvsTIk2DuymypDaZLIlGyBIm4V+MiH+zU0",
    "GCG5+U6jmt3qMBe8tqL/2eN73lKCILLTTVXBSd3aGNoTfE04LfHjtAu3Vd8LRsco6nt66KhI3XB8XJoIqCShgd8Q43VO",
    "5QKBgQC2uplnIp4ikfKKpRov/x3cFFPQFQGOijWdwoDyQkwyPbBya9cNNTG9KgF+jRyvnSYaLM1/JWCcv9r2sPzAl/r6",
    "EYgvhJCMogH/1klJSKUfTvJnIZ5QOfOTYqZYb2n1Sq3QvkpWtCssgftSvXC4+4JGSrVqsBMk3pecUabtVzY93QKBgQDe",
    "f15usUdMf8ZM1DiW5jnZRXGT4LstchrSWk261VMuku+nnfs0zWHnn1nEeAp9Da70PmShd9BQAT3/LH4/j59dmyH7oifO",
    "+ly2O3M4xa+Q9jnUw5ECR/30zHumoOBhiGwBL/351U2OeoS8wKA7lMWPIhrNvXpIYfeMSc5XjBwpaQKBgEpFgkDHc1s9",
    "00XDYeeMXIitwntbbmyPhMeA3YSaqfnp1SRM7PYzXuoyfrT/il9fErOk7kn12VUdLlUDD1kA7URjh+U4jsB6wTFJ2jPt",
    "USBuqFx+76hQRc7sVAyyDHFlT0z/a5veU4YdtxekZILrx8Hmb+LTepSL3TfugFkMD8IJAoGBANoRuwnU8NtaRe/cmq98",
    "8eAL5qBINVTKeF0+hRGTevfBmbFaAlhqTLhPNiVo3okg72xw3NE5xBXQbanxahNOZKi76cuypcPtWBHSBXU0whL7SPn3",
    "NuoI8WV9IO1FKysAHzepzbzUxvOexIvUEfP/Q0YD/jrIJPsI4U+wKJXfoV7D"
);
const TEST_JWK_N: &str = concat!(
    "n_cJXPz0efL_kyUrpj45-sYaLLr6zWTqasQcPsPcGufbegDCRIK4c1NTeL7-48bpuBf9qRqpiNQOg49lj4wxmn6Ltji3",
    "fXhtz9LBPiwtNq669kKL0Lmvu0hRdqi6KM5hN-hTdOqIoH_Y63Ct2f-af4i37vzuzhGQzXDblelAZ50D3ccvAyQ96RtC",
    "89mmzTj_t9H1s5DmIO3mOuiLGbJw2CDUg7ps1r2VTAXHqhwpbIybllvFqdU0A2IJCLK1nJHne-qvDRFOKQ4bMG4hazGd",
    "27di8TU6BaZXgcS9mhanZ4_A6IcrMjvXnMITb9xflAEb2DN9RorLH7RRWPhWx1-ssQ"
);
const TEST_JWK_E: &str = "AQAB";

fn test_jwks_json(kid: &str) -> String {
    serde_json::json!({
        "keys": [
            { "kid": "ignored-ec", "kty": "EC" },
            { "kid": kid, "kty": "RSA", "alg": "RS256", "n": TEST_JWK_N, "e": TEST_JWK_E }
        ]
    })
    .to_string()
}

#[expect(clippy::too_many_arguments, reason = "test JWT builder helper")]
fn sign_test_jwt_with_iss(
    alg: &str,
    kid: &str,
    iss: &str,
    aud: &str,
    exp: u64,
    iat: u64,
    project_id: &str,
    zone: &str,
    instance_name: &str,
) -> String {
    let header = serde_json::json!({ "alg": alg, "kid": kid, "typ": "JWT" });
    let payload = serde_json::json!({
        "iss": iss,
        "aud": aud,
        "exp": exp,
        "iat": iat,
        "google": {
            "compute_engine": {
                "project_id": project_id,
                "zone": zone,
                "instance_name": instance_name,
            }
        }
    });
    let h = URL_SAFE_NO_PAD.encode(header.to_string().as_bytes());
    let p = URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes());
    let signing_input = format!("{h}.{p}");
    let der = STANDARD.decode(TEST_RSA_PKCS8_B64).unwrap();
    let kp = RsaKeyPair::from_pkcs8(&der).unwrap();
    let rng = SystemRandom::new();
    let mut sig = vec![0u8; kp.public().modulus_len()];
    kp.sign(&RSA_PKCS1_SHA256, &rng, signing_input.as_bytes(), &mut sig)
        .unwrap();
    format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(&sig))
}

#[expect(clippy::too_many_arguments, reason = "test JWT builder helper")]
fn sign_test_jwt(
    alg: &str,
    kid: &str,
    aud: &str,
    exp: u64,
    iat: u64,
    project_id: &str,
    zone: &str,
    instance_name: &str,
) -> String {
    sign_test_jwt_with_iss(
        alg,
        kid,
        crate::enrollment::GOOGLE_JWT_ISSUER,
        aud,
        exp,
        iat,
        project_id,
        zone,
        instance_name,
    )
}

fn write_elastic_pool(dir: &TempDir, extra_elastic: &str) -> std::path::PathBuf {
    let host_toml = dir.path().join("host.toml");
    fs::write(
        &host_toml,
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let sa_file = dir.path().join("sa.json");
    fs::write(&sa_file, "{}").unwrap();
    let pool_toml = dir.path().join("pool.toml");
    fs::write(
        &pool_toml,
        format!(
            "[mgr]\nkey_file = \"mgr.key\"\n\n[[hosts]]\nname = \"local-1\"\ncontext = \"local-1\"\nplatform = \"linux/amd64\"\nkinds = [\"container\"]\nconfig = \"host.toml\"\n\n{extra_elastic}\n"
        ),
    )
    .unwrap();
    pool_toml
}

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

#[test]
fn elastic_pool_config_validates_bounds_platform_kinds_and_credentials() {
    let dir = TempDir::new().unwrap();
    let valid_pool = write_elastic_pool(
        &dir,
        "[[elastic]]\nname = \"gcp-small\"\nprovider = \"gce\"\nproject = \"proj-1\"\nzone = \"europe-west4-a\"\ninstance_group = \"mig-1\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 4\ncredentials_file = \"sa.json\"\n",
    );
    let configured = load_configured_pool(&valid_pool).unwrap();
    assert_eq!(configured.elastic_groups.len(), 1);
    let group = &configured.elastic_groups[0];
    assert_eq!(group.name, "gcp-small");
    assert_eq!(group.kinds, vec![wrq_core::JobKind::Container]);
    assert_eq!(group.scale_out_after_secs, 60);
    assert_eq!(group.idle_secs, 600);
    assert_eq!(group.max_host_hours_per_day, 24);

    // Non-live provider without credentials_file and explicit kinds succeeds.
    let fake_pool = write_elastic_pool(
        &dir,
        "[[elastic]]\nname = \"fake-g\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"mig\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nkinds = [\"container\", \"tla\", \"quint\"]\nmin_hosts = 1\nmax_hosts = 2\n",
    );
    let fake_cfg = load_configured_pool(&fake_pool).unwrap();
    assert_eq!(fake_cfg.elastic_groups[0].kinds.len(), 3);

    let bad_tpl = dir.path().join("bad-host.toml");
    fs::write(&bad_tpl, "not valid toml = = =").unwrap();

    // Invalid cases: empty name, min_hosts > max_hosts, missing platform, empty platform,
    // missing credentials_file for gce, nonexistent credentials_file, duplicate group name,
    // missing host_template, invalid host_template.
    for bad in [
        "[[elastic]]\nname = \"\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"bad-bounds\"\nprovider = \"gce\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 5\nmax_hosts = 2\ncredentials_file = \"sa.json\"\n",
        "[[elastic]]\nname = \"no-plat\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"empty-plat\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"no-creds\"\nprovider = \"gce\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"missing-creds\"\nprovider = \"gce\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\ncredentials_file = \"nope.json\"\n",
        "[[elastic]]\nname = \"dup\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n\n[[elastic]]\nname = \"dup\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"no-tpl\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"missing.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"bad-tpl\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"bad-host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
    ] {
        let p = write_elastic_pool(&dir, bad);
        assert!(load_configured_pool(&p).is_err(), "expected error for:\n{bad}");
    }
}

#[tokio::test]
async fn runtime_iroh_enrollment_survives_restart_and_refuses_mismatch_and_departure() {
    let dir = TempDir::new().unwrap();
    let pool_toml = write_elastic_pool(
        &dir,
        "[[elastic]]\nname = \"gcp-small\"\nprovider = \"gce\"\nproject = \"my-gcp-project\"\nzone = \"europe-west4-a\"\ninstance_group = \"wrq-elastic-small\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 4\ncredentials_file = \"sa.json\"\n",
    );
    let configured = load_configured_pool(&pool_toml).unwrap();
    let mgr_key = SecretKey::generate();
    let audience = mgr_key.public().to_string();
    let verifier: Arc<dyn EnrollmentVerifier> =
        Arc::new(GceJwtVerifier::with_static_jwks(&test_jwks_json("k1")).unwrap());
    let static_hosts: std::collections::BTreeSet<String> =
        configured.pool.hosts.keys().cloned().collect();
    let authority = Arc::new(EnrollmentAuthority::new(
        configured.elastic_groups.clone(),
        static_hosts.clone(),
        Arc::clone(&verifier),
        EnrolledHosts::default(),
        audience.clone(),
    ));

    let hub = Arc::new(
        QuicRunnerHub::bind_iroh_with_enrollment(
            mgr_key.clone(),
            IrohRelayConfig::Disabled,
            BTreeMap::new(),
            Some(Arc::clone(&authority)),
            "mgr-elastic".into(),
            "runner-tok".into(),
        )
        .await
        .unwrap(),
    );
    let hub_addr = hub.iroh_addr().unwrap();
    let now = now_unix_secs();

    let mk_hello = |host: &str, cred: Option<String>| Hello {
        protocol_version: PROTOCOL_VERSION,
        capabilities: CAP_EXEC_V1 | CAP_TELEMETRY_V1,
        host: host.to_owned(),
        instance: host.to_owned(),
        runner_version: "0.1.0-test".to_owned(),
        auth_token: "runner-tok".to_owned(),
        host_config_json: None,
        platform: String::new(),
        kinds: Vec::new(),
        enrollment_credential: cred,
    };

    let vm1_key = SecretKey::generate();
    let other_key = SecretKey::generate();

    // 1. Unenrolled host without credential is refused.
    assert!(IrohRunnerClient::connect(
        vm1_key.clone(),
        IrohRelayConfig::Disabled,
        hub_addr.clone(),
        mk_hello("wrq-vm-1", None),
    )
    .await
    .is_err());

    // 2. Wrong project/zone or expired JWT is refused.
    let wrong_proj = sign_test_jwt(
        "RS256",
        "k1",
        &audience,
        now + 300,
        now,
        "wrong-proj",
        "europe-west4-a",
        "wrq-vm-1",
    );
    assert!(IrohRunnerClient::connect(
        vm1_key.clone(),
        IrohRelayConfig::Disabled,
        hub_addr.clone(),
        mk_hello("wrq-vm-1", Some(wrong_proj)),
    )
    .await
    .is_err());

    let expired_jwt = sign_test_jwt(
        "RS256",
        "k1",
        &audience,
        now - 10,
        now - 60,
        "my-gcp-project",
        "europe-west4-a",
        "wrq-vm-1",
    );
    assert!(IrohRunnerClient::connect(
        vm1_key.clone(),
        IrohRelayConfig::Disabled,
        hub_addr.clone(),
        mk_hello("wrq-vm-1", Some(expired_jwt)),
    )
    .await
    .is_err());

    // 3. Valid JWT enrolls wrq-vm-1 live without restarting the coordinator.
    let valid_jwt = sign_test_jwt(
        "RS256",
        "k1",
        &audience,
        now + 300,
        now,
        "my-gcp-project",
        "europe-west4-a",
        "wrq-vm-1",
    );
    let (vm1_client, welcome) = IrohRunnerClient::connect(
        vm1_key.clone(),
        IrohRelayConfig::Disabled,
        hub_addr.clone(),
        mk_hello("wrq-vm-1", Some(valid_jwt.clone())),
    )
    .await
    .unwrap();
    assert_eq!(welcome.manager_id, "mgr-elastic");

    for _ in 0..50 {
        if hub.is_connected("wrq-vm-1") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(hub.is_connected("wrq-vm-1"));

    // Sync into coordinator pool and persist to SQLite.
    let coord_root = dir.path().join("coord");
    fs::create_dir_all(&coord_root).unwrap();
    let db_path = coord_root.join("state.sqlite");
    let store = SqliteStore::open(&db_path).unwrap();
    let mut coord =
        Coordinator::open_pool(store, coord_root.clone(), configured.pool.clone(), 1000).unwrap();
    let mut remotes = Runners::new();
    let mut epoch = 0u64;
    let synced = sync_registered_runners(&mut coord, &mut remotes, &hub, &mut epoch).unwrap();
    assert_eq!(synced, 1);
    assert!(coord
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .contains_key("wrq-vm-1"));
    assert!(coord.state.enrolled_hosts.is_active("wrq-vm-1"));

    // 4. Mismatched identity: another key presenting valid JWT for wrq-vm-1 is refused!
    assert!(IrohRunnerClient::connect(
        other_key.clone(),
        IrohRelayConfig::Disabled,
        hub_addr.clone(),
        mk_hello("wrq-vm-1", Some(valid_jwt.clone())),
    )
    .await
    .is_err());

    // 5. Same endpoint_id trying to enroll as a different instance name is refused!
    let vm2_jwt = sign_test_jwt(
        "RS256",
        "k1",
        &audience,
        now + 300,
        now,
        "my-gcp-project",
        "europe-west4-a",
        "wrq-vm-2",
    );
    assert!(authority
        .enroll_connecting_runner(vm1_key.public(), "wrq-vm-2", &vm2_jwt, now)
        .is_err());

    // 5b. Elastic instance_name colliding with a static host ("local-1") is refused,
    // and idempotent re-enrollment with the same endpoint_id succeeds.
    let static_collision_jwt = sign_test_jwt(
        "RS256",
        "k1",
        &audience,
        now + 300,
        now,
        "my-gcp-project",
        "europe-west4-a",
        "local-1",
    );
    assert!(authority
        .enroll_connecting_runner(other_key.public(), "local-1", &static_collision_jwt, now)
        .is_err());
    let re_enrolled = authority
        .enroll_connecting_runner(vm1_key.public(), "wrq-vm-1", &valid_jwt, now)
        .unwrap();
    assert_eq!(re_enrolled.host, "wrq-vm-1");

    // 6. Coordinator restart retains wrq-vm-1 and its bound endpoint_id without editing pool.toml!
    vm1_client.close();
    hub.shutdown();
    drop(coord);

    let reloaded_cfg = load_configured_pool(&pool_toml).unwrap();
    let restarted_store = SqliteStore::open(&db_path).unwrap();
    let mut restarted = Coordinator::open_pool(
        restarted_store,
        coord_root.clone(),
        reloaded_cfg.pool.clone(),
        1000,
    )
    .unwrap();
    assert!(restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .contains_key("wrq-vm-1"));
    assert_eq!(
        restarted
            .state
            .enrolled_hosts
            .active_identities()
            .get(&vm1_key.public())
            .map(String::as_str),
        Some("wrq-vm-1")
    );

    // Reopen hub with persisted enrolled_hosts: wrq-vm-1 reconnects cleanly even without re-sending JWT,
    // and coordinator's [[elastic]] template/kinds override any untrusted self-reported Hello fields!
    let restarted_auth = Arc::new(EnrollmentAuthority::new(
        reloaded_cfg.elastic_groups.clone(),
        static_hosts,
        Arc::clone(&verifier),
        restarted.state.enrolled_hosts.clone(),
        audience.clone(),
    ));
    let hub2 = Arc::new(
        QuicRunnerHub::bind_iroh_with_enrollment(
            mgr_key,
            IrohRelayConfig::Disabled,
            BTreeMap::new(),
            Some(Arc::clone(&restarted_auth)),
            "mgr-elastic".into(),
            "runner-tok".into(),
        )
        .await
        .unwrap(),
    );
    let hub2_addr = hub2.iroh_addr().unwrap();
    let mut untrusted_hello = mk_hello("wrq-vm-1", None);
    untrusted_hello.platform = "linux/arm64".into();
    untrusted_hello.kinds = vec![wrq_core::JobKind::Tla, wrq_core::JobKind::Quint];
    let (vm1_reconnected, _) = IrohRunnerClient::connect(
        vm1_key.clone(),
        IrohRelayConfig::Disabled,
        hub2_addr.clone(),
        untrusted_hello,
    )
    .await
    .unwrap();
    for _ in 0..50 {
        if hub2.is_connected("wrq-vm-1") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(hub2.is_connected("wrq-vm-1"));
    let connected_vm1 = hub2
        .connected_hosts()
        .into_iter()
        .find(|r| r.host == "wrq-vm-1")
        .unwrap();
    assert_eq!(connected_vm1.platform, "linux/amd64");
    assert_eq!(connected_vm1.kinds, vec![wrq_core::JobKind::Container]);
    assert!(connected_vm1.host_config.is_some());

    // 7. Clean departure revokes identity, removes host from pool, and refuses future reconnects.
    restarted
        .depart_enrolled_host(Some(&hub2), "wrq-vm-1")
        .unwrap();
    assert!(!restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .contains_key("wrq-vm-1"));
    assert!(!restarted.state.enrolled_hosts.is_active("wrq-vm-1"));
    assert!(restarted
        .depart_enrolled_host(Some(&hub2), "nonexistent")
        .is_err());

    assert!(IrohRunnerClient::connect(
        vm1_key,
        IrohRelayConfig::Disabled,
        hub2_addr,
        mk_hello("wrq-vm-1", Some(valid_jwt)),
    )
    .await
    .is_err());

    vm1_reconnected.close();
    hub2.shutdown();

    // 8. Restart after departure keeps the departed host out of the pool (both static+elastic and elastic-only).
    let final_store = SqliteStore::open(&db_path).unwrap();
    let final_coord =
        Coordinator::open_pool(final_store, coord_root.clone(), reloaded_cfg.pool, 1000).unwrap();
    assert!(!final_coord
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .contains_key("wrq-vm-1"));
    assert!(final_coord.state.enrolled_hosts.hosts["wrq-vm-1"].departed);
    drop(final_coord);

    // Elastic-only restart (Pool::empty) retains active enrolled hosts and prunes departed ones.
    let elastic_only_root = dir.path().join("elastic-only");
    fs::create_dir_all(&elastic_only_root).unwrap();
    let eo_db = elastic_only_root.join("state.sqlite");
    let eo_store = SqliteStore::open(&eo_db).unwrap();
    let mut eo_coord = Coordinator::open_pool(
        eo_store,
        elastic_only_root.clone(),
        wrq_core::Pool::empty(100),
        1000,
    )
    .unwrap();
    let host_tpl = reloaded_cfg.elastic_groups[0].host_template.clone();
    for (name, departed) in [("vm-live", false), ("vm-gone", true)] {
        eo_coord
            .state
            .pool
            .as_mut()
            .unwrap()
            .register_or_update_host(wrq_core::PoolHost {
                name: name.to_owned(),
                context: name.to_owned(),
                container: "wrq-runner".to_owned(),
                platform: "linux/amd64".to_owned(),
                kinds: vec![wrq_core::JobKind::Container],
                accept: None,
                ledger: wrq_core::Ledger::new(host_tpl.clone()),
                volumes: std::collections::BTreeSet::new(),
                available: true,
            });
        eo_coord.state.enrolled_hosts.hosts.insert(
            name.to_owned(),
            crate::enrollment::EnrolledHost {
                host: name.to_owned(),
                group: "gcp-small".to_owned(),
                endpoint_id: SecretKey::generate().public().to_string(),
                platform: "linux/amd64".to_owned(),
                kinds: vec![wrq_core::JobKind::Container],
                host_config: host_tpl.clone(),
                enrolled_at_secs: 1,
                departed,
            },
        );
    }
    let eo_state = eo_coord.state.clone();
    drop(eo_coord);
    let mut eo_save = SqliteStore::open(&eo_db).unwrap();
    crate::Store::save(&mut eo_save, &eo_state).unwrap();
    drop(eo_save);

    let eo_reopen = SqliteStore::open(&eo_db).unwrap();
    let eo_restarted = Coordinator::open_pool(
        eo_reopen,
        elastic_only_root,
        wrq_core::Pool::empty(100),
        1000,
    )
    .unwrap();
    let eo_hosts = &eo_restarted.state.pool.as_ref().unwrap().hosts;
    assert!(eo_hosts.contains_key("vm-live"));
    assert!(!eo_hosts.contains_key("vm-gone"));
}
