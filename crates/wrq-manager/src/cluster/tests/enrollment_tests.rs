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
    IrohRelayConfig, Manager, SqliteStore,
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

include!("enrollment_tests/jwt_verification.rs");
include!("enrollment_tests/pool_config.rs");
include!("enrollment_tests/iroh_enrollment.rs");
include!("enrollment_tests/host_drain.rs");
