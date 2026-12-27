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

    // Multi-zone template group with burst default min_hosts = 0 and explicit provisioning_strategy.
    let tpl_pool = write_elastic_pool(
        &dir,
        "[[elastic]]\nname = \"gcp-burst\"\nprovider = \"gce\"\nproject = \"proj-1\"\nzones = [\"europe-west4-a\", \"europe-west4-b\"]\ninstance_template = \"wrq-tpl\"\nprovisioning_strategy = \"try_spot_then_std\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmax_hosts = 4\ncredentials_file = \"sa.json\"\n",
    );
    let tpl_cfg = load_configured_pool(&tpl_pool).unwrap();
    let burst = &tpl_cfg.elastic_groups[0];
    assert_eq!(burst.min_hosts, 0);
    assert_eq!(burst.zones, vec!["europe-west4-a", "europe-west4-b"]);
    assert!(burst.allows_zone("europe-west4-b"));
    assert!(!burst.allows_zone("us-central1-a"));
    assert_eq!(burst.instance_template.as_deref(), Some("wrq-tpl"));
    assert_eq!(
        burst.provisioning_strategy,
        crate::pool_config::ProvisioningStrategy::TrySpotThenStd
    );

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
        "[[elastic]]\nname = \"both-zones\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"a\"\nzones = [\"b\"]\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"empty-zone\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"dup-zones\"\nprovider = \"fake\"\nproject = \"p\"\nzones = [\"a\", \"a\"]\ninstance_template = \"t\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"multi-zone-mig\"\nprovider = \"fake\"\nproject = \"p\"\nzones = [\"a\", \"b\"]\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"both-mig-tpl\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"a\"\ninstance_group = \"m\"\ninstance_template = \"t\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmax_hosts = 2\n",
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

    // 7. Clean departure requires draining + removable (or lost), revokes identity, removes host
    // from pool, and refuses future reconnects.
    assert!(restarted
        .depart_enrolled_host(Some(&hub2), "wrq-vm-1")
        .is_err());
    restarted.start_drain_host(Some(&hub2), "wrq-vm-1").unwrap();
    assert!(restarted
        .try_mark_host_removable(Some(&hub2), "wrq-vm-1")
        .unwrap());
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
                phase: if departed {
                    crate::enrollment::ElasticHostPhase::Departed
                } else {
                    crate::enrollment::ElasticHostPhase::Serving
                },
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

// r[verify cluster.elastic-scale]
#[tokio::test]
async fn elastic_host_drain_blocks_placements_and_refuses_removable_while_work_remains() {
    use crate::enrollment::{ElasticHostPhase, EnrolledHost};
    use crate::{Job, Source};
    use std::collections::BTreeSet;
    use wrq_core::{HostConfig, HostEvent, JobKind, Ledger, Pool, PoolHost};
    use wrq_runner::Phase;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("state.sqlite");
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();

    let host_tpl = HostConfig::parse(
        "[cpus]\ntla = [0]\ngeneral = [1]\n[memory]\ntotal = \"4GiB\"\nreserve = \"1GiB\"\n",
    )
    .unwrap();
    let static_host = PoolHost {
        name: "static-1".into(),
        context: "local".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container, JobKind::Tla],
        accept: None,
        ledger: Ledger::new(host_tpl.clone()),
        volumes: BTreeSet::new(),
        available: true,
    };
    let store = SqliteStore::open(&db_path).unwrap();
    let mut coord = Coordinator::open_pool(
        store,
        root.clone(),
        Pool::new(vec![static_host.clone()], 100).unwrap(),
        1000,
    )
    .unwrap();

    // Enroll elastic host `vm-drain` into both pool and enrolled_hosts.
    let ep_id = SecretKey::generate().public();
    let elastic_pool_host = PoolHost {
        name: "vm-drain".into(),
        context: "vm-drain".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container, JobKind::Tla],
        accept: None,
        ledger: Ledger::new(host_tpl.clone()),
        volumes: BTreeSet::new(),
        available: true,
    };
    coord
        .state
        .pool
        .as_mut()
        .unwrap()
        .register_or_update_host(elastic_pool_host);
    coord.state.enrolled_hosts.hosts.insert(
        "vm-drain".into(),
        EnrolledHost {
            host: "vm-drain".into(),
            group: "gcp-small".into(),
            endpoint_id: ep_id.to_string(),
            platform: "linux/amd64".into(),
            kinds: vec![JobKind::Container, JobKind::Tla],
            host_config: host_tpl.clone(),
            enrolled_at_secs: 100,
            departed: false,
            phase: ElasticHostPhase::Serving,
        },
    );

    // Build an enrollment authority + hub to test phase synchronization.
    let group = crate::pool_config::ElasticGroupConfig {
        name: "gcp-small".into(),
        provider: "gce".into(),
        project: "my-proj".into(),
        zone: "us-central1-a".into(),
        zones: vec!["us-central1-a".into()],
        instance_group: "wrq-ig".into(),
        instance_template: None,
        provisioning_strategy: crate::pool_config::ProvisioningStrategy::TrySpotThenStd,
        platform: "linux/amd64".into(),
        host_template: host_tpl.clone(),
        kinds: vec![JobKind::Container, JobKind::Tla],
        min_hosts: 0,
        max_hosts: 2,
        scale_out_after_secs: 60,
        idle_secs: 300,
        max_host_hours_per_day: 24,
        credentials_file: None,
    };
    let verifier = Arc::new(GceJwtVerifier::with_static_jwks(&test_jwks_json("k1")).unwrap());
    let auth = Arc::new(EnrollmentAuthority::new(
        vec![group],
        BTreeSet::from(["static-1".to_owned()]),
        verifier,
        coord.state.enrolled_hosts.clone(),
        "wrq-test".into(),
    ));
    let hub = Arc::new(
        QuicRunnerHub::bind_iroh_with_enrollment(
            SecretKey::generate(),
            IrohRelayConfig::Disabled,
            BTreeMap::new(),
            Some(auth.clone()),
            "mgr-drain".into(),
            "runner-tok".into(),
        )
        .await
        .unwrap(),
    );

    // Invalid transitions before draining.
    assert!(coord.cancel_drain_host(Some(&hub), "vm-drain").is_err());
    assert!(coord
        .try_mark_host_removable(Some(&hub), "vm-drain")
        .is_err());
    assert!(coord.start_drain_host(Some(&hub), "nonexistent").is_err());
    assert!(coord
        .try_mark_host_removable(Some(&hub), "nonexistent")
        .is_err());

    // Start drain: pool stops accepting placements even after HostEvent::Answered.
    coord.start_drain_host(Some(&hub), "vm-drain").unwrap();
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-drain"].effective_phase(),
        ElasticHostPhase::Draining
    );
    assert_eq!(
        auth.host_record("vm-drain").unwrap().effective_phase(),
        ElasticHostPhase::Draining
    );
    {
        let pool = coord.state.pool.as_mut().unwrap();
        let _ = pool.contact("vm-drain", HostEvent::Answered, 5_000);
        assert!(!pool.host_accepts_placements("vm-drain"));
    }

    // Cancel drain restores Serving, then re-drain for removable checks.
    coord.cancel_drain_host(Some(&hub), "vm-drain").unwrap();
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-drain"].effective_phase(),
        ElasticHostPhase::Serving
    );
    assert!(coord
        .state
        .pool
        .as_ref()
        .unwrap()
        .host_accepts_placements("vm-drain"));
    coord.start_drain_host(Some(&hub), "vm-drain").unwrap();
    // Idempotent second start_drain succeeds.
    coord.start_drain_host(Some(&hub), "vm-drain").unwrap();

    // Helper to build a minimal Job record on `vm-drain`.
    let make_job = |id: &str, phase: Phase| -> Job {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "source": Source {
                project: "test-proj".into(),
                worktree: "/tmp/wt".into(),
                agent: None,
                branch: Some("main".into()),
                repository: None,
                owner: None,
            },
            "name": "test",
            "job_file": "",
            "args": [],
            "tree": root,
            "phase": phase,
            "outcome": null,
            "submitted_ms": 1,
            "cpu_ids": [],
            "attempt": null,
            "fault": null,
            "host": "vm-drain",
            "lease_until": 0
        }))
        .unwrap()
    };

    // 1. Active attempts (Running, Stopping, cleaning_up, host_lost_cpu_hold) block removable,
    // while a running job on another host (`static-1`) does not.
    let mut other_host_job = make_job("job-other", Phase::Running);
    other_host_job.host = Some("static-1".into());
    coord.state.jobs.insert("job-other".into(), other_host_job);
    assert!(!coord.host_has_active_work("vm-drain"));

    coord
        .state
        .jobs
        .insert("job-run".into(), make_job("job-run", Phase::Running));
    assert!(coord.host_has_active_work("vm-drain"));
    assert!(!coord
        .try_mark_host_removable(Some(&hub), "vm-drain")
        .unwrap());
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-drain"].effective_phase(),
        ElasticHostPhase::Draining
    );
    coord.state.jobs.get_mut("job-run").unwrap().phase = Phase::Stopping;
    assert!(coord.host_has_active_work("vm-drain"));
    coord.state.jobs.get_mut("job-run").unwrap().phase = Phase::Ended;
    coord.state.jobs.get_mut("job-run").unwrap().cleaning_up = true;
    assert!(coord.host_has_active_work("vm-drain"));
    coord.state.jobs.get_mut("job-run").unwrap().cleaning_up = false;
    coord
        .state
        .jobs
        .get_mut("job-run")
        .unwrap()
        .host_lost_cpu_hold = true;
    assert!(coord.host_has_active_work("vm-drain"));
    coord
        .state
        .jobs
        .get_mut("job-run")
        .unwrap()
        .host_lost_cpu_hold = false;
    assert!(!coord.host_has_active_work("vm-drain"));

    // Static host drain and cancel-drain work without requiring enrollment.
    coord.start_drain_host(Some(&hub), "static-1").unwrap();
    assert!(coord.state.pool.as_ref().unwrap().is_draining("static-1"));
    coord.cancel_drain_host(Some(&hub), "static-1").unwrap();
    assert!(!coord.state.pool.as_ref().unwrap().is_draining("static-1"));

    // 2. Unsettled placement preparation blocks removable while active, NOT once Ended.
    let mut prep_job = make_job("job-prep", Phase::Queued);
    prep_job.placement_preparation = Some(crate::pool_placement_lease::Preparation::new(
        "inst-1".into(),
        10,
    ));
    coord.state.jobs.insert("job-prep".into(), prep_job);
    assert!(!coord
        .try_mark_host_removable(Some(&hub), "vm-drain")
        .unwrap());
    // When the job finishes normally, placement_preparation may remain on the ended record
    // and must NOT block host removal.
    coord.state.jobs.get_mut("job-prep").unwrap().phase = Phase::Ended;
    assert!(!coord.host_has_active_work("vm-drain"));
    coord
        .state
        .jobs
        .get_mut("job-prep")
        .unwrap()
        .placement_preparation = None;

    // 3. Unsettled placement lease blocks removable.
    let mut lease_job = make_job("job-lease", Phase::Queued);
    lease_job.placement_lease = Some(
        serde_json::from_value(serde_json::json!({
            "grant": {
                "instance": "inst-1",
                "deadline_ms": 500
            },
            "renew_at": 250
        }))
        .unwrap(),
    );
    coord.state.jobs.insert("job-lease".into(), lease_job);
    assert!(!coord
        .try_mark_host_removable(Some(&hub), "vm-drain")
        .unwrap());
    coord
        .state
        .jobs
        .get_mut("job-lease")
        .unwrap()
        .placement_lease = None;

    // 4. Pinned checkpoint (paused TLA/Quint job) blocks removable.
    let mut paused_job = make_job("job-ckpt", Phase::Paused);
    paused_job.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: "att-ckpt".into(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    coord.state.jobs.insert("job-ckpt".into(), paused_job);
    assert!(!coord
        .try_mark_host_removable(Some(&hub), "vm-drain")
        .unwrap());
    coord.state.jobs.get_mut("job-ckpt").unwrap().phase = Phase::Ended;
    coord.state.jobs.get_mut("job-ckpt").unwrap().checkpoint = None;

    // Once all work is zero, try_mark_host_removable succeeds and persists Removable.
    assert!(coord
        .try_mark_host_removable(Some(&hub), "vm-drain")
        .unwrap());
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-drain"].effective_phase(),
        ElasticHostPhase::Removable
    );
    assert_eq!(
        auth.host_record("vm-drain").unwrap().effective_phase(),
        ElasticHostPhase::Removable
    );
    // Cannot drain or cancel-drain from Removable.
    assert!(coord.start_drain_host(Some(&hub), "vm-drain").is_err());
    assert!(coord.cancel_drain_host(Some(&hub), "vm-drain").is_err());

    // Restart coordinator: Removable phase and pool.draining survive restart!
    drop(coord);
    let reopen = SqliteStore::open(&db_path).unwrap();
    let mut restarted = Coordinator::open_pool(
        reopen,
        root.clone(),
        Pool::new(vec![static_host], 100).unwrap(),
        1000,
    )
    .unwrap();
    assert_eq!(
        restarted.state.enrolled_hosts.hosts["vm-drain"].effective_phase(),
        ElasticHostPhase::Removable
    );
    assert!(restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .is_draining("vm-drain"));
    assert!(!restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .host_accepts_placements("vm-drain"));

    // Departing while Removable refuses if active work somehow appeared, succeeds when empty.
    restarted
        .state
        .jobs
        .insert("job-race".into(), make_job("job-race", Phase::Running));
    assert!(restarted
        .depart_enrolled_host(Some(&hub), "vm-drain")
        .is_err());
    restarted.state.jobs.remove("job-race");

    // Departing clears pool.draining and marks Departed.
    restarted
        .depart_enrolled_host(Some(&hub), "vm-drain")
        .unwrap();
    assert_eq!(
        restarted.state.enrolled_hosts.hosts["vm-drain"].effective_phase(),
        ElasticHostPhase::Departed
    );
    assert!(!restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .is_draining("vm-drain"));
    assert!(!restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .contains_key("vm-drain"));

    // Verify mark_host_lost from Serving, Draining, and Removable, plus build-pin release.
    for (name, target_phase) in [
        ("vm-spot-serving", ElasticHostPhase::Serving),
        ("vm-spot-draining", ElasticHostPhase::Draining),
        ("vm-spot-removable", ElasticHostPhase::Removable),
    ] {
        restarted.state.enrolled_hosts.hosts.insert(
            name.into(),
            EnrolledHost {
                host: name.into(),
                group: "gcp-small".into(),
                endpoint_id: SecretKey::generate().public().to_string(),
                platform: "linux/amd64".into(),
                kinds: vec![JobKind::Container],
                host_config: host_tpl.clone(),
                enrolled_at_secs: 200,
                departed: false,
                phase: target_phase,
            },
        );
        restarted
            .state
            .pool
            .as_mut()
            .unwrap()
            .register_or_update_host(PoolHost {
                name: name.into(),
                context: name.into(),
                container: "wrq-runner".into(),
                platform: "linux/amd64".into(),
                kinds: vec![JobKind::Container],
                accept: None,
                ledger: Ledger::new(host_tpl.clone()),
                volumes: BTreeSet::new(),
                available: true,
            });
        if name == "vm-spot-serving" {
            let build_pin = wrq_core::PoolJob {
                request: wrq_core::JobRequest {
                    id: wrq_core::JobId::new("spot-build-pin"),
                    kind: JobKind::Container,
                    size: None,
                    cpus: Some(1),
                    memory_mib: Some(512),
                    priority: None,
                },
                name: None,
                source: None,
                platforms: Some(vec!["linux/amd64".into()]),
                volumes: BTreeSet::new(),
                pinned: Some(name.into()),
                requires_privileged: false,
                tmpfs_mib: 0,
                log_reserve_mib: 0,
                ci: false,
            };
            restarted
                .state
                .pool
                .as_mut()
                .unwrap()
                .submit(build_pin)
                .unwrap();
        }
        restarted.mark_host_lost(Some(&hub), name).unwrap();
        assert_eq!(
            restarted.state.enrolled_hosts.hosts[name].effective_phase(),
            ElasticHostPhase::Lost
        );
        assert!(restarted.state.pool.as_ref().unwrap().is_draining(name));
        assert!(!restarted.state.pool.as_ref().unwrap().hosts[name].available);
        if name == "vm-spot-serving" {
            assert_eq!(
                restarted
                    .state
                    .pool
                    .as_ref()
                    .unwrap()
                    .pinned_host(&wrq_core::JobId::new("spot-build-pin")),
                None
            );
            assert!(restarted
                .state
                .pool
                .as_mut()
                .unwrap()
                .withdraw(&wrq_core::JobId::new("spot-build-pin")));
        }
    }
    restarted
        .depart_enrolled_host(Some(&hub), "vm-spot-serving")
        .unwrap();
    assert_eq!(
        restarted.state.enrolled_hosts.hosts["vm-spot-serving"].effective_phase(),
        ElasticHostPhase::Departed
    );
    // Cannot transition Departed -> Lost.
    assert!(restarted
        .mark_host_lost(Some(&hub), "vm-spot-serving")
        .is_err());

    // Direct EnrolledHosts::mark_removable error paths + legacy departed JSON without `phase`.
    assert!(restarted
        .state
        .enrolled_hosts
        .mark_removable("missing-host")
        .is_err());
    assert!(restarted
        .state
        .enrolled_hosts
        .mark_removable("vm-spot-serving")
        .is_err());
    let legacy: EnrolledHost = serde_json::from_value(serde_json::json!({
        "host": "vm-legacy",
        "group": "gcp-small",
        "endpoint_id": SecretKey::generate().public().to_string(),
        "platform": "linux/amd64",
        "kinds": ["Container"],
        "host_config": restarted.state.enrolled_hosts.hosts["vm-spot-serving"].host_config,
        "enrolled_at_secs": 1,
        "departed": true
    }))
    .unwrap();
    assert_eq!(legacy.effective_phase(), ElasticHostPhase::Departed);

    // EnrollmentAuthority::set_phase refuses to un-depart an already departed host.
    auth.set_phase("vm-drain", ElasticHostPhase::Serving);
    assert_eq!(
        auth.host_record("vm-drain").unwrap().effective_phase(),
        ElasticHostPhase::Departed
    );

    // Real lagging-hub-snapshot + connected-runner test: hub holds `vm-lag` as Serving while
    // coordinator holds it as Draining (and then Removable), and coordinator also has
    // `vm-spot-draining` (not in hub).
    let lag_key = SecretKey::generate();
    let lag_ep = lag_key.public();
    let lag_record = EnrolledHost {
        host: "vm-lag".into(),
        group: "gcp-small".into(),
        endpoint_id: lag_ep.to_string(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        host_config: host_tpl.clone(),
        enrolled_at_secs: 300,
        departed: false,
        phase: ElasticHostPhase::Serving,
    };
    let mut lag_initial = EnrolledHosts::default();
    lag_initial
        .hosts
        .insert("vm-lag".into(), lag_record.clone());
    let lag_auth = Arc::new(EnrollmentAuthority::new(
        vec![crate::pool_config::ElasticGroupConfig {
            name: "gcp-small".into(),
            provider: "gce".into(),
            project: "my-proj".into(),
            zone: "us-central1-a".into(),
            zones: vec!["us-central1-a".into()],
            instance_group: "wrq-ig".into(),
            instance_template: None,
            provisioning_strategy: crate::pool_config::ProvisioningStrategy::TrySpotThenStd,
            platform: "linux/amd64".into(),
            host_template: host_tpl.clone(),
            kinds: vec![JobKind::Container],
            min_hosts: 0,
            max_hosts: 2,
            scale_out_after_secs: 60,
            idle_secs: 300,
            max_host_hours_per_day: 24,
            credentials_file: None,
        }],
        BTreeSet::from(["static-1".to_owned()]),
        Arc::new(GceJwtVerifier::with_static_jwks(&test_jwks_json("k1")).unwrap()),
        lag_initial,
        "wrq-test".into(),
    ));
    let lag_hub = Arc::new(
        QuicRunnerHub::bind_iroh_with_enrollment(
            SecretKey::generate(),
            IrohRelayConfig::Disabled,
            BTreeMap::from([(lag_ep, "vm-lag".to_owned())]),
            Some(lag_auth.clone()),
            "mgr-lag".into(),
            "runner-tok".into(),
        )
        .await
        .unwrap(),
    );
    let lag_addr = lag_hub.iroh_addr().unwrap();
    let _lag_client = IrohRunnerClient::connect(
        lag_key,
        IrohRelayConfig::Disabled,
        lag_addr,
        Hello {
            protocol_version: PROTOCOL_VERSION,
            capabilities: CAP_EXEC_V1 | CAP_TELEMETRY_V1,
            host: "vm-lag".into(),
            instance: "vm-lag".into(),
            runner_version: "0.1.0-test".into(),
            auth_token: "runner-tok".into(),
            host_config_json: None,
            platform: String::new(),
            kinds: Vec::new(),
            enrollment_credential: None,
        },
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !lag_hub.connected_hosts().iter().any(|r| r.host == "vm-lag") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let mut lag_draining = lag_record;
    lag_draining.phase = ElasticHostPhase::Draining;
    restarted
        .state
        .enrolled_hosts
        .hosts
        .insert("vm-lag".into(), lag_draining);
    let mut remotes = Runners::new();
    let mut epoch = u64::MAX; // force sync pass
    let _ = sync_registered_runners(&mut restarted, &mut remotes, &lag_hub, &mut epoch).unwrap();
    // Coordinator-owned Draining phase is preserved, pool re-applies drain, and coordinator-only
    // hosts are NOT dropped.
    assert_eq!(
        restarted.state.enrolled_hosts.hosts["vm-lag"].effective_phase(),
        ElasticHostPhase::Draining
    );
    assert!(restarted.state.pool.as_ref().unwrap().is_draining("vm-lag"));
    assert!(!restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .host_accepts_placements("vm-lag"));
    assert!(restarted
        .state
        .enrolled_hosts
        .hosts
        .contains_key("vm-spot-draining"));
    // Once Removable, sync_registered_runners skips re-registering the connected runner into pool.
    assert!(restarted.try_mark_host_removable(None, "vm-lag").unwrap());
    restarted
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .remove("vm-lag");
    let mut epoch_rem = u64::MAX;
    let _ =
        sync_registered_runners(&mut restarted, &mut remotes, &lag_hub, &mut epoch_rem).unwrap();
    assert!(!restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .contains_key("vm-lag"));
    // Hub-side departure propagates into coordinator on sync.
    lag_auth.set_phase("vm-lag", ElasticHostPhase::Departed);
    let mut epoch2 = u64::MAX;
    let _ = sync_registered_runners(&mut restarted, &mut remotes, &lag_hub, &mut epoch2).unwrap();
    assert_eq!(
        restarted.state.enrolled_hosts.hosts["vm-lag"].effective_phase(),
        ElasticHostPhase::Departed
    );
}
