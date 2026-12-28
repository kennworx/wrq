use crate::{
    cloud_provider::{CloudInstance, CloudInstanceStatus, CloudProvider},
    gce_provider::GceProvider,
    pool_config::ElasticGroupConfig,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::signature::{RsaPublicKeyComponents, RSA_PKCS1_2048_8192_SHA256};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
};
use tempfile::TempDir;
use wrq_core::{HostConfig, JobKind};

// Test-only RSA-2048 PKCS#8 private key and matching public components (never used in production).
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

fn test_pem() -> String {
    format!("-----BEGIN PRIVATE KEY-----\n{TEST_RSA_PKCS8_B64}\n-----END PRIVATE KEY-----\n")
}

fn write_sa_file(dir: &TempDir, token_uri: &str) -> PathBuf {
    let path = dir.path().join("sa.json");
    let body = serde_json::json!({
        "client_email": "wrq-elastic@test-proj.iam.gserviceaccount.com",
        "private_key": test_pem(),
        "token_uri": token_uri,
    });
    fs::write(&path, serde_json::to_string(&body).unwrap()).unwrap();
    path
}

fn test_group(creds: Option<PathBuf>) -> ElasticGroupConfig {
    let host_template = HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1,2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    ElasticGroupConfig {
        name: "gcp-small".into(),
        provider: "gce".into(),
        project: "test-proj".into(),
        zone: "europe-west4-a".into(),
        zones: vec!["europe-west4-a".into()],
        instance_group: "wrq-mig".into(),
        instance_template: None,
        provisioning_strategy: crate::pool_config::ProvisioningStrategy::TrySpotThenStd,
        platform: "linux/amd64".into(),
        host_template,
        kinds: vec![JobKind::Container],
        min_hosts: 0,
        max_hosts: 4,
        scale_out_after_secs: 60,
        idle_secs: 600,
        max_host_hours_per_day: 24,
        credentials_file: creds,
    }
}

#[derive(Debug, Clone)]
struct RecordedReq {
    method: String,
    path: String,
    auth: Option<String>,
    body: String,
}

fn spawn_fake_gce_server(
    expected_requests: usize,
    handler: impl Fn(&RecordedReq) -> (u16, String) + Send + 'static,
) -> (String, Arc<Mutex<Vec<RecordedReq>>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_bg = Arc::clone(&recorded);
    let handle = thread::spawn(move || {
        for _ in 0..expected_requests {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end;
            loop {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    header_end = buf.len();
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
            }
            let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
            let content_len = head
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            while buf.len() < header_end + content_len {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            let first_line = head.lines().next().unwrap_or("");
            let method = first_line
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_owned();
            let path = first_line
                .split_whitespace()
                .nth(1)
                .unwrap_or("")
                .to_owned();
            let auth = head.lines().find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("authorization")
                    .then(|| v.trim().to_owned())
            });
            let body =
                String::from_utf8_lossy(&buf[header_end..header_end + content_len]).into_owned();
            let req = RecordedReq {
                method,
                path,
                auth,
                body,
            };
            let (status, resp_body) = handler(&req);
            recorded_bg.lock().unwrap().push(req);
            let reason = if status == 200 { "OK" } else { "ERROR" };
            let resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        }
    });
    (format!("http://{addr}"), recorded, handle)
}

#[test]
fn gce_provider_oauth_jwt_list_pagination_resize_and_delete() {
    let dir = TempDir::new().unwrap();
    let token_hits = Arc::new(AtomicUsize::new(0));
    let token_hits_bg = Arc::clone(&token_hits);
    // 1 token exchange + 2 list pages + 1 resize + 1 deleteInstances = 5 requests
    let (base, recorded, handle) = spawn_fake_gce_server(5, move |req| {
        if req.path == "/token" {
            token_hits_bg.fetch_add(1, Ordering::SeqCst);
            // Verify RS256 JWT assertion signature against the matching RSA public key.
            let assertion = form_urlencoded::parse(req.body.as_bytes())
                .find(|(k, _)| k == "assertion")
                .map(|(_, v)| v.into_owned())
                .expect("assertion param");
            let parts: Vec<&str> = assertion.split('.').collect();
            assert_eq!(parts.len(), 3);
            let sig = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
            let n = URL_SAFE_NO_PAD.decode(TEST_JWK_N).unwrap();
            let e = URL_SAFE_NO_PAD.decode(TEST_JWK_E).unwrap();
            RsaPublicKeyComponents { n: &n, e: &e }
                .verify(
                    &RSA_PKCS1_2048_8192_SHA256,
                    format!("{}.{}", parts[0], parts[1]).as_bytes(),
                    &sig,
                )
                .expect("valid RS256 OAuth JWT signature");
            return (
                200,
                serde_json::json!({"access_token": "tok-123", "expires_in": 3600}).to_string(),
            );
        }
        assert_eq!(req.auth.as_deref(), Some("Bearer tok-123"));
        if req.path.ends_with("/listManagedInstances") {
            assert!(
                req.body.is_empty(),
                "listManagedInstances must send empty body"
            );
            return (
                200,
                serde_json::json!({
                    "managedInstances": [
                        {
                            "instance": "https://www.googleapis.com/compute/v1/projects/test-proj/zones/europe-west4-a/instances/wrq-vm-1",
                            "instanceStatus": "RUNNING",
                            "currentAction": "NONE"
                        },
                        {
                            "instance": "https://www.googleapis.com/compute/v1/projects/test-proj/zones/europe-west4-a/instances/wrq-vm-2",
                            "instanceStatus": "PROVISIONING",
                            "currentAction": "CREATING"
                        }
                    ],
                    "nextPageToken": "page-2"
                })
                .to_string(),
            );
        }
        if req.path.contains("/listManagedInstances?pageToken=page-2") {
            return (
                200,
                serde_json::json!({
                    "managedInstances": [
                        {
                            "instance": "zones/europe-west4-a/instances/wrq-vm-3",
                            "instanceStatus": "STOPPING",
                            "currentAction": "NONE"
                        },
                        {
                            "instance": "zones/europe-west4-a/instances/wrq-vm-4",
                            "instanceStatus": "RUNNING",
                            "currentAction": "DELETING"
                        },
                        {
                            "instance": "zones/europe-west4-a/instances/wrq-vm-5",
                            "instanceStatus": "TERMINATED",
                            "currentAction": "NONE"
                        },
                        {
                            "instance": "zones/europe-west4-a/instances/wrq-vm-6",
                            "instanceStatus": "WEIRD",
                            "currentAction": "NONE"
                        }
                    ]
                })
                .to_string(),
            );
        }
        if req.path.ends_with("/resize?size=3") {
            assert!(req.body.is_empty(), "resize must send empty body");
            return (200, "{}".to_owned());
        }
        if req.path.ends_with("/deleteInstances") {
            let parsed: serde_json::Value = serde_json::from_str(&req.body).unwrap();
            assert_eq!(
                parsed["instances"],
                serde_json::json!(["zones/europe-west4-a/instances/wrq-vm-1"])
            );
            return (200, "{}".to_owned());
        }
        (404, "{}".to_owned())
    });

    let creds = write_sa_file(&dir, &format!("{base}/token"));
    let group = test_group(Some(creds));
    let provider = GceProvider::with_api_base(&base);

    let listed = provider.list(&group).unwrap();
    assert_eq!(
        listed,
        vec![
            CloudInstance {
                name: "wrq-vm-1".into(),
                status: CloudInstanceStatus::Running
            },
            CloudInstance {
                name: "wrq-vm-2".into(),
                status: CloudInstanceStatus::Booting
            },
            CloudInstance {
                name: "wrq-vm-3".into(),
                status: CloudInstanceStatus::Stopping
            },
            CloudInstance {
                name: "wrq-vm-4".into(),
                status: CloudInstanceStatus::Deleting
            },
            CloudInstance {
                name: "wrq-vm-5".into(),
                status: CloudInstanceStatus::Terminated
            },
            CloudInstance {
                name: "wrq-vm-6".into(),
                status: CloudInstanceStatus::Unknown
            },
        ]
    );
    provider.create(&group, 3).unwrap();
    provider.delete(&group, &["wrq-vm-1".to_owned()]).unwrap();
    // Empty delete is a no-op (no HTTP request).
    provider.delete(&group, &[]).unwrap();

    handle.join().unwrap();
    // Token was cached across all three API calls.
    assert_eq!(token_hits.load(Ordering::SeqCst), 1);
    assert_eq!(recorded.lock().unwrap().len(), 5);
}

#[test]
fn gce_provider_enforces_bounds_sanitizes_errors_and_rejects_bad_inputs() {
    let dir = TempDir::new().unwrap();
    let provider = GceProvider::default();

    // Missing credentials_file
    let no_creds = test_group(None);
    let err = provider.list(&no_creds).unwrap_err();
    assert!(err.to_string().contains("credentials_file"));

    // desired_size > max_hosts
    let err = provider.create(&no_creds, 5).unwrap_err();
    assert!(err.to_string().contains("exceeds"));

    // Path traversal / dot-segment / invalid instance name rejected before HTTP call
    let err = provider
        .delete(&no_creds, &["../evil".to_owned()])
        .unwrap_err();
    assert!(err.to_string().contains("invalid characters"));
    let err = provider.delete(&no_creds, &[".".to_owned()]).unwrap_err();
    assert!(err.to_string().contains("invalid characters"));

    // Invalid project segment
    let mut bad_proj = test_group(None);
    bad_proj.project = String::new();
    assert!(provider.list(&bad_proj).is_err());

    // HTTP 401 invalidates cached token, refreshes once, and succeeds on retry.
    let auth_attempts = Arc::new(AtomicUsize::new(0));
    let auth_attempts_bg = Arc::clone(&auth_attempts);
    let (base_401, _rec_401, handle_401) = spawn_fake_gce_server(4, move |req| {
        if req.path == "/token" {
            let n = auth_attempts_bg.fetch_add(1, Ordering::SeqCst) + 1;
            return (
                200,
                serde_json::json!({"access_token": format!("tok-{n}"), "expires_in": 3600})
                    .to_string(),
            );
        }
        if req.auth.as_deref() == Some("Bearer tok-1") {
            return (401, "unauthorized".to_owned());
        }
        assert_eq!(req.auth.as_deref(), Some("Bearer tok-2"));
        (200, "{}".to_owned())
    });
    let creds_401 = write_sa_file(&dir, &format!("{base_401}/token"));
    let group_401 = test_group(Some(creds_401));
    let provider_401 = GceProvider::with_api_base(&base_401);
    provider_401.create(&group_401, 1).unwrap();
    handle_401.join().unwrap();
    assert_eq!(auth_attempts.load(Ordering::SeqCst), 2);

    // HTTP 403 error sanitized (never echoes token or private key)
    let (base, _recorded, handle) = spawn_fake_gce_server(2, |req| {
        if req.path == "/token" {
            (
                200,
                serde_json::json!({"access_token": "super-secret-token", "expires_in": 3600})
                    .to_string(),
            )
        } else {
            (403, "forbidden".to_owned())
        }
    });
    let creds = write_sa_file(&dir, &format!("{base}/token"));
    let group = test_group(Some(creds));
    let local_provider = GceProvider::with_api_base(&base);
    let err = local_provider.create(&group, 1).unwrap_err().to_string();
    assert!(err.contains("HTTP 403"), "got {err}");
    assert!(!err.contains("super-secret-token"));
    assert!(!err.contains("PRIVATE KEY"));
    handle.join().unwrap();

    // Malformed PEM rejected cleanly
    let bad_sa = dir.path().join("bad-sa.json");
    fs::write(
        &bad_sa,
        serde_json::json!({
            "client_email": "x@y.iam.gserviceaccount.com",
            "private_key": "not-a-pem",
            "token_uri": format!("{base}/token"),
        })
        .to_string(),
    )
    .unwrap();
    let err = local_provider
        .list(&test_group(Some(bad_sa)))
        .unwrap_err()
        .to_string();
    assert!(err.contains("PEM"), "got {err}");

    // Transport error (closed loopback port) is sanitized cleanly.
    let closed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);
    let closed_base = format!("http://{closed_addr}");
    let closed_sa = write_sa_file(&dir, &format!("{closed_base}/token"));
    let closed_provider = GceProvider::with_api_base(&closed_base);
    let err = closed_provider
        .list(&test_group(Some(closed_sa)))
        .unwrap_err()
        .to_string();
    assert!(err.contains("transport error"), "got {err}");
}

fn handle_template_req(
    req: &RecordedReq,
    insert_calls: &std::sync::atomic::AtomicUsize,
) -> (u16, String) {
    if req.path == "/token" {
        return (
            200,
            serde_json::json!({"access_token": "tok-tpl", "expires_in": 3600}).to_string(),
        );
    }
    if req.method == "GET" && req.path.contains("/zones/zone-a/instances?") {
        if req.path.contains("pageToken=p2") {
            return (
                200,
                serde_json::json!({"items": [{"name": "wrq-existing-a", "status": "RUNNING"}]})
                    .to_string(),
            );
        }
        return (
            200,
            serde_json::json!({"items": [{"name": "", "status": "RUNNING"}], "nextPageToken": "p2"})
                .to_string(),
        );
    }
    if req.method == "GET" && req.path.contains("/zones/zone-b/instances?") {
        return (
            200,
            serde_json::json!({"items": [{"name": "wrq-existing-b", "status": "PROVISIONING"}]})
                .to_string(),
        );
    }
    if req.method == "POST" && req.path.contains("/instances?sourceInstanceTemplate=") {
        let n = insert_calls.fetch_add(1, Ordering::SeqCst);
        if matches!(n, 0 | 1 | 3 | 4) {
            return (
                404,
                serde_json::json!({"error": {"code": 404, "message": "ZONE_RESOURCE_POOL_EXHAUSTED"}})
                    .to_string(),
            );
        }
        if n == 6 {
            return (403, "forbidden".to_owned());
        }
        return (200, serde_json::json!({"status": "RUNNING"}).to_string());
    }
    if req.method == "DELETE" && req.path.contains("/zones/zone-a/instances/wrq-existing-a") {
        return (200, "{}".to_owned());
    }
    if req.method == "DELETE" && req.path.contains("/zones/zone-b/instances/wrq-existing-b") {
        return (404, "{}".to_owned());
    }
    if req.method == "DELETE" && req.path.contains("/zones/zone-a/instances/wrq-unknown") {
        return (500, "boom".to_owned());
    }
    (404, format!("unexpected {} {}", req.method, req.path))
}

#[test]
fn gce_provider_template_multi_zone_spot_fallback_list_and_delete() {
    let dir = TempDir::new().unwrap();
    let insert_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let insert_bg = Arc::clone(&insert_calls);

    // fresh_provider: 1 token + create(3): 3 list + 3 inserts + list: 3 list
    // delete_provider: 1 token + delete(cache miss): 3 list + 2 deletes + delete(unknown -> 500): 3 list + 1 delete
    // fresh_provider: spot_only create: 3 list + 2 inserts + std_only create: 3 list + 1 insert
    // + 403 create: 3 list + 1 insert = 33 requests
    let (base, seen, handle) =
        spawn_fake_gce_server(33, move |req| handle_template_req(req, &insert_bg));

    let creds = write_sa_file(&dir, &format!("{base}/token"));
    let mut group = test_group(Some(creds));
    group.zone = "zone-a".into();
    group.zones = vec!["zone-a".into(), "zone-b".into()];
    group.instance_group.clear();
    group.instance_template = Some("wrq-runner-tpl".into());
    group.provisioning_strategy = crate::pool_config::ProvisioningStrategy::TrySpotThenStd;

    // Test delete cache-miss refresh on a fresh provider (and pre-network invalid name rejection).
    let fresh_provider = GceProvider::with_api_base(&base);
    assert!(fresh_provider
        .delete(&group, &["../bad".to_owned()])
        .is_err());
    fresh_provider.create(&group, 3).unwrap();
    assert_eq!(fresh_provider.list(&group).unwrap().len(), 2);
    let delete_provider = GceProvider::with_api_base(&base);
    // Cache-miss triggers list across both zones, then deletes in each VM's actual zone.
    delete_provider
        .delete(
            &group,
            &["wrq-existing-a".to_owned(), "wrq-existing-b".to_owned()],
        )
        .unwrap();
    // Unknown VM falls back to primary zone and surfaces sanitized HTTP 500.
    let del_err = delete_provider
        .delete(&group, &["wrq-unknown".to_owned()])
        .unwrap_err()
        .to_string();
    assert!(del_err.contains("HTTP 500"), "got {del_err}");

    group.provisioning_strategy = crate::pool_config::ProvisioningStrategy::SpotOnly;
    let err = fresh_provider.create(&group, 3).unwrap_err().to_string();
    assert!(err.contains("exhausted capacity"), "got {err}");

    group.provisioning_strategy = crate::pool_config::ProvisioningStrategy::StdOnly;
    fresh_provider.create(&group, 3).unwrap();
    let err_403 = fresh_provider.create(&group, 3).unwrap_err().to_string();
    assert!(err_403.contains("HTTP 403"), "got {err_403}");

    handle.join().unwrap();
    let reqs = seen.lock().unwrap();
    let inserts: Vec<&RecordedReq> = reqs
        .iter()
        .filter(|r| r.method == "POST" && r.path.contains("sourceInstanceTemplate="))
        .collect();
    assert_eq!(inserts.len(), 7);
    assert!(inserts[0].path.contains("/zones/zone-a/") && inserts[0].body.contains("\"SPOT\""));
    assert!(inserts[1].path.contains("/zones/zone-b/") && inserts[1].body.contains("\"SPOT\""));
    assert!(inserts[2].path.contains("/zones/zone-a/") && inserts[2].body.contains("\"STANDARD\""));
    assert!(inserts[5].path.contains("/zones/zone-a/") && inserts[5].body.contains("\"STANDARD\""));

    // Cover helper edge cases (special chars, empty group name, empty zones fallback).
    assert_eq!(
        crate::gce_provider::gce_label_value("My.Group!"),
        "my-group-"
    );
    assert_eq!(crate::gce_provider::gce_label_value(""), "wrq");
    assert!(crate::gce_provider::new_instance_name("My.Group!").starts_with("wrq-my-group-"));
    assert!(crate::gce_provider::new_instance_name("---").starts_with("wrq-"));
    group.zones.clear();
    assert_eq!(group.effective_zones(), vec!["zone-a"]);
}
