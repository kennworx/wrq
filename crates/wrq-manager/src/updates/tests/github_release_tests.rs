//! Gate tests for GitHub Release update checks and prebuilt verified binary bundle staging.

use crate::{
    github_release::{
        candidate_release, check_release, github_repo_api, http_get_asset, lookup_sha256,
        normalize_tar_path, server_bundle_name, stage_release_candidate,
        stage_release_candidate_for_arch,
    },
    update_check::{Check, Gate},
    SqliteStore, Trigger, VersionBuild,
};
use flate2::{write::GzEncoder, Compression};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};
use tempfile::TempDir;
use wrq_core::{UpdateConfig, UpdateSource};
use wrq_runner::test_http::{Header, Request, Response, Server};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const OTHER_COMMIT: &str = "fedcba9876543210fedcba9876543210fedcba98";
const VERSION: &str = "0.1.0-0123456-20261220T150000Z";

struct FixtureServer {
    base: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FixtureServer {
    fn start(handler: impl Fn(Request, &str) + Send + 'static) -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let base_bg = base.clone();
        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                if let Ok(Some(req)) = server.recv_timeout(Duration::from_millis(10)) {
                    handler(req, &base_bg);
                }
            }
        });
        Self {
            base,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            handle.join().unwrap();
        }
    }
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(bytes).unwrap();
    gz.finish().unwrap()
}

fn build_test_tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar_buf = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_buf);
        for (path, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, path, *data).unwrap();
        }
        builder.finish().unwrap();
    }
    gzip(&tar_buf)
}

fn build_server_bundle() -> Vec<u8> {
    let mut tar_buf = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_buf);
        let mut dir_hdr = tar::Header::new_gnu();
        dir_hdr.set_entry_type(tar::EntryType::Directory);
        dir_hdr.set_size(0);
        dir_hdr.set_mode(0o755);
        dir_hdr.set_cksum();
        builder
            .append_data(&mut dir_hdr, "ui", std::io::empty())
            .unwrap();
        for (path, data) in [
            ("./wrq", fake_wrq_script()),
            ("wrqd", fake_wrq_script()),
            (
                "ui/index.html",
                b"<!doctype html><title>wrq</title>".to_vec(),
            ),
        ] {
            let mut hdr = tar::Header::new_gnu();
            hdr.set_size(data.len() as u64);
            hdr.set_mode(0o644);
            hdr.set_cksum();
            builder
                .append_data(&mut hdr, path, data.as_slice())
                .unwrap();
        }
        builder.finish().unwrap();
    }
    gzip(&tar_buf)
}

fn sha256_of(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn fake_wrq_script() -> Vec<u8> {
    format!(
        "#!/bin/sh\necho '{{\"protocol\":{},\"ledger_schema\":{}}}'\n",
        wrq_core::PROTOCOL_VERSION,
        crate::LEDGER_SCHEMA
    )
    .into_bytes()
}

fn config_for(repo_url: String, token_file: PathBuf) -> UpdateConfig {
    let mut cfg: UpdateConfig = toml::from_str(&format!(
        "source = 'github-release'\nrepository = '{repo_url}'\n"
    ))
    .unwrap();
    cfg.token_file = token_file;
    assert_eq!(cfg.source, UpdateSource::GithubRelease);
    cfg
}

fn test_build(repo_url: &str, commit: &str, version: &str) -> VersionBuild {
    VersionBuild::new(repo_url, "", commit, version, Trigger::Person).unwrap()
}

fn release_json(bundle_name: &str, bundle_url: &str, sums_url: &str, commitish: &str) -> String {
    serde_json::json!({
        "tag_name": "v0.1.0",
        "target_commitish": commitish,
        "assets": [
            { "name": bundle_name, "browser_download_url": bundle_url },
            { "name": "SHA256SUMS", "browser_download_url": sums_url }
        ]
    })
    .to_string()
}

#[test]
fn github_repo_api_and_bundle_helpers_validate_inputs() {
    assert_eq!(
        github_repo_api("https://github.com/martynovs/wrq")
            .unwrap()
            .as_str(),
        "https://api.github.com/repos/martynovs/wrq"
    );
    assert_eq!(
        github_repo_api("https://github.com/martynovs/wrq.git")
            .unwrap()
            .as_str(),
        "https://api.github.com/repos/martynovs/wrq"
    );
    let _ = github_repo_api("http://github.com/martynovs/wrq").unwrap_err();
    let _ = github_repo_api("https://user:pass@github.com/martynovs/wrq").unwrap_err();
    let _ = github_repo_api("https://github.com/martynovs/wrq?x=1").unwrap_err();
    let _ = github_repo_api("https://github.com/only-owner").unwrap_err();

    assert_eq!(
        server_bundle_name("v0.1.0", "x86_64").unwrap(),
        "wrqd-v0.1.0-x86_64-unknown-linux-gnu.tar.gz"
    );
    assert_eq!(
        server_bundle_name("v0.1.0", "aarch64").unwrap(),
        "wrqd-v0.1.0-aarch64-unknown-linux-gnu.tar.gz"
    );
    let _ = server_bundle_name("v0.1.0", "riscv64").unwrap_err();

    let good_hash = "a".repeat(64);
    let sums = format!("badline\n{good_hash}  *wrqd-v0.1.0-x86_64-unknown-linux-gnu.tar.gz\n");
    assert_eq!(
        lookup_sha256(&sums, "wrqd-v0.1.0-x86_64-unknown-linux-gnu.tar.gz").unwrap(),
        good_hash
    );
    let _ = lookup_sha256(&sums, "missing.tar.gz").unwrap_err();
    assert_eq!(
        normalize_tar_path(std::path::Path::new("./wrq")).unwrap(),
        std::path::Path::new("wrq")
    );
}

fn start_end_to_end_server(saw_auth_on_asset: Arc<AtomicBool>) -> FixtureServer {
    let bundle = build_server_bundle();
    let host_bundle = server_bundle_name("v0.1.0", std::env::consts::ARCH).unwrap();
    let sums = format!("{}  {host_bundle}\n", sha256_of(&bundle));
    FixtureServer::start(move |req, base| {
        let url = req.url().to_owned();
        let has_auth = req.headers().iter().any(|h| h.field.equiv("authorization"));
        if url == "/repos/martynovs/wrq/releases/latest" {
            let body = release_json(
                &host_bundle,
                &format!("{base}/redirect/bundle.tar.gz"),
                &format!("{base}/dl/SHA256SUMS"),
                "main",
            );
            req.respond(Response::from_string(body)).unwrap();
        } else if url == "/repos/martynovs/wrq/git/ref/tags/v0.1.0" {
            let body = serde_json::json!({ "object": { "type": "tag", "sha": "f".repeat(40) } });
            req.respond(Response::from_string(body.to_string()))
                .unwrap();
        } else if url == format!("/repos/martynovs/wrq/git/tags/{}", "f".repeat(40)) {
            let body = serde_json::json!({ "object": { "type": "commit", "sha": COMMIT } });
            req.respond(Response::from_string(body.to_string()))
                .unwrap();
        } else if url == "/redirect/bundle.tar.gz" {
            if has_auth {
                saw_auth_on_asset.store(true, Ordering::SeqCst);
            }
            let loc = Header::from_bytes(
                &b"Location"[..],
                format!("{base}/dl/bundle.tar.gz").as_bytes(),
            )
            .unwrap();
            req.respond(Response::empty(302).with_header(loc)).unwrap();
        } else if url == "/dl/SHA256SUMS" {
            if has_auth {
                saw_auth_on_asset.store(true, Ordering::SeqCst);
            }
            req.respond(Response::from_string(sums.clone())).unwrap();
        } else if url == "/dl/bundle.tar.gz" {
            if has_auth {
                saw_auth_on_asset.store(true, Ordering::SeqCst);
            }
            req.respond(Response::from_data(bundle.clone())).unwrap();
        }
    })
}

#[test]
fn github_release_check_redirect_stage_and_finish_candidate_end_to_end() {
    let dir = TempDir::new().unwrap();
    let token_path = dir.path().join("gh-token");
    fs::write(&token_path, "ghp_test_token\n").unwrap();

    let saw_auth_on_asset = Arc::new(AtomicBool::new(false));
    let fixture = start_end_to_end_server(Arc::clone(&saw_auth_on_asset));

    let repo_url = format!("{}/martynovs/wrq", fixture.base);
    let cfg = config_for(repo_url.clone(), token_path);
    let _ = check_release(&cfg, "dev").unwrap_err();
    assert_eq!(
        crate::update_check::check(&cfg, "0.1.0-0123456-20261220T140000Z"),
        Check::UpToDate
    );
    assert_eq!(
        check_release(&cfg, "0.1.0-abcdef0-20261220T140000Z").unwrap(),
        Check::Newer {
            commit: COMMIT.into(),
            gate: Gate::Green,
        }
    );
    assert_eq!(
        crate::update_check::candidate_release(&cfg, COMMIT).unwrap(),
        "0.1.0"
    );
    let _ = candidate_release(&cfg, OTHER_COMMIT).unwrap_err();

    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let build = test_build(&repo_url, COMMIT, VERSION);
    let job_id = crate::version_build::job_id(VERSION);
    let pre_existing = dir
        .path()
        .join("attempts")
        .join(&job_id)
        .join("outputs")
        .join("candidate");
    fs::create_dir_all(&pre_existing).unwrap();
    fs::write(pre_existing.join("stale"), b"old").unwrap();

    let job = stage_release_candidate(dir.path(), &job_id, &build, &cfg).unwrap();
    assert!(!saw_auth_on_asset.load(Ordering::SeqCst));
    assert!(!pre_existing.join("stale").exists());

    let record =
        crate::finish_candidate(&store, dir.path(), &job, VERSION, COMMIT, Trigger::Person)
            .unwrap();
    assert!(record.binary_sha256.is_some());
    let staged_bin = dir.path().join("versions").join(VERSION).join("wrq");
    assert!(staged_bin.is_file());
    assert_ne!(
        fs::metadata(&staged_bin).unwrap().permissions().mode() & 0o111,
        0
    );
    assert!(dir
        .path()
        .join("versions")
        .join(VERSION)
        .join("ui/index.html")
        .is_file());
    assert!(dir
        .path()
        .join("versions")
        .join(VERSION)
        .join("manifest.toml")
        .is_file());
}

#[test]
fn github_release_rejects_sha256_mismatch_and_handles_lightweight_tag() {
    let dir = TempDir::new().unwrap();
    let bundle = build_test_tar_gz(&[("wrq", &fake_wrq_script())]);
    let wrong_sums = format!(
        "{}  wrqd-v0.1.0-x86_64-unknown-linux-gnu.tar.gz\n",
        "0".repeat(64)
    );
    let fixture = FixtureServer::start(move |req, base| {
        let url = req.url().to_owned();
        if url == "/repos/martynovs/wrq/releases/latest" {
            let body = release_json(
                "wrqd-v0.1.0-x86_64-unknown-linux-gnu.tar.gz",
                &format!("{base}/dl/bundle.tar.gz"),
                &format!("{base}/dl/SHA256SUMS"),
                "main",
            );
            req.respond(Response::from_string(body)).unwrap();
        } else if url == "/repos/martynovs/wrq/git/ref/tags/v0.1.0" {
            let body = serde_json::json!({ "object": { "type": "commit", "sha": COMMIT } });
            req.respond(Response::from_string(body.to_string()))
                .unwrap();
        } else if url == "/dl/SHA256SUMS" {
            req.respond(Response::from_string(wrong_sums.clone()))
                .unwrap();
        } else if url == "/dl/bundle.tar.gz" {
            req.respond(Response::from_data(bundle.clone())).unwrap();
        }
    });

    let repo_url = format!("{}/martynovs/wrq", fixture.base);
    let cfg = config_for(repo_url.clone(), PathBuf::new());
    let mismatch_build = test_build(&repo_url, OTHER_COMMIT, "0.1.0-fedcba9-20261220T150000Z");
    let err = stage_release_candidate_for_arch(
        dir.path(),
        "ver-mismatch",
        &mismatch_build,
        &cfg,
        "x86_64",
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("does not match requested"), "err: {err}");

    let build = test_build(&repo_url, COMMIT, VERSION);
    let err = stage_release_candidate_for_arch(dir.path(), "ver-missing", &build, &cfg, "aarch64")
        .unwrap_err()
        .to_string();
    assert!(err.contains("missing asset"), "err: {err}");

    let err = stage_release_candidate_for_arch(dir.path(), "ver-bad", &build, &cfg, "x86_64")
        .unwrap_err()
        .to_string();
    assert!(err.contains("SHA-256 mismatch"), "err: {err}");
}

#[test]
fn github_release_rejects_bad_tokens_api_errors_and_insecure_redirects() {
    let dir = TempDir::new().unwrap();
    let empty_tok = dir.path().join("empty-tok");
    fs::write(&empty_tok, "  \n").unwrap();
    let cfg_empty = config_for("http://127.0.0.1:1/martynovs/wrq".into(), empty_tok);
    let _ = check_release(&cfg_empty, VERSION).unwrap_err();
    let cfg_missing = config_for(
        "http://127.0.0.1:1/martynovs/wrq".into(),
        dir.path().join("does-not-exist"),
    );
    let _ = check_release(&cfg_missing, VERSION).unwrap_err();

    let fixture = FixtureServer::start(move |req, base| {
        let url = req.url().to_owned();
        let asset = "wrqd-v0.1.0-x86_64-unknown-linux-gnu.tar.gz";
        if url == "/repos/martynovs/api-302/releases/latest" {
            req.respond(Response::empty(302)).unwrap();
        } else if url == "/repos/martynovs/insecure/releases/latest" {
            let body = release_json(
                asset,
                "http://example.com/bundle.tar.gz",
                &format!("{base}/dl/sums"),
                COMMIT,
            );
            req.respond(Response::from_string(body)).unwrap();
        } else if url == "/repos/martynovs/loop/releases/latest" {
            let body = release_json(
                asset,
                &format!("{base}/dl/loop"),
                &format!("{base}/dl/loop"),
                COMMIT,
            );
            req.respond(Response::from_string(body)).unwrap();
        } else if url == "/repos/martynovs/asset-204/releases/latest" {
            let body = release_json(
                asset,
                &format!("{base}/dl/no-content"),
                &format!("{base}/dl/sums"),
                COMMIT,
            );
            req.respond(Response::from_string(body)).unwrap();
        } else if url == "/repos/martynovs/asset-err/releases/latest" {
            let body = release_json(
                asset,
                "http://127.0.0.1:1/unreachable",
                &format!("{base}/dl/sums"),
                COMMIT,
            );
            req.respond(Response::from_string(body)).unwrap();
        } else if url == "/dl/sums" {
            req.respond(Response::from_string(format!(
                "{}  {asset}\n",
                "a".repeat(64)
            )))
            .unwrap();
        } else if url == "/dl/loop" {
            let loc =
                Header::from_bytes(&b"Location"[..], format!("{base}/dl/loop").as_bytes()).unwrap();
            req.respond(Response::empty(302).with_header(loc)).unwrap();
        } else if url == "/dl/no-content" {
            req.respond(Response::empty(204)).unwrap();
        }
    });

    let api_302 = config_for(
        format!("{}/martynovs/api-302", fixture.base),
        PathBuf::new(),
    );
    assert!(check_release(&api_302, VERSION)
        .unwrap_err()
        .to_string()
        .contains("unexpected HTTP 302"));

    for (slug, expected) in [
        ("insecure", "URL must be HTTPS"),
        ("loop", "exceeded 5 redirects"),
        ("asset-204", "returned HTTP 204"),
        ("asset-err", "GitHub asset download failed"),
    ] {
        let repo_url = format!("{}/martynovs/{slug}", fixture.base);
        let cfg = config_for(repo_url.clone(), PathBuf::new());
        let build = test_build(&repo_url, COMMIT, VERSION);
        let err = stage_release_candidate_for_arch(dir.path(), slug, &build, &cfg, "x86_64")
            .unwrap_err()
            .to_string();
        assert!(err.contains(expected), "{slug}: {err}");
    }
}

#[test]
fn version_check_reports_spawn_failure_and_expired_deadline() {
    let dir = TempDir::new().unwrap();
    let binary = dir.path().join("wrq");
    let error = super::run_version_check(&binary, Duration::ZERO).unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::NotFound
    );
    fs::write(&binary, "#!/bin/sh\nwhile :; do :; done\n").unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    let error = super::run_version_check(&binary, Duration::ZERO).unwrap_err();
    assert!(error.to_string().contains("version --check timed out"));
}

#[test]
fn failed_bundle_publish_preserves_dangling_link_and_removes_candidate() {
    let dir = TempDir::new().unwrap();
    let versions = dir.path().join("versions");
    fs::create_dir(&versions).unwrap();
    let target = versions.join(VERSION);
    std::os::unix::fs::symlink("missing", &target).unwrap();
    let bundle = build_server_bundle();
    let error = super::install_verified_bundle(dir.path(), VERSION, &bundle).unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::NotADirectory
    );
    assert_eq!(fs::read_link(target).unwrap(), PathBuf::from("missing"));
    assert_eq!(fs::read_dir(versions).unwrap().count(), 1);
}

#[test]
fn github_release_rejects_unsafe_tar_and_broken_binary() {
    let dir = TempDir::new().unwrap();
    let mut symlink_tar = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut symlink_tar);
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(tar::EntryType::Symlink);
        hdr.set_size(0);
        hdr.set_cksum();
        builder
            .append_link(&mut hdr, "evil", "/etc/passwd")
            .unwrap();
        builder.finish().unwrap();
    }
    let symlink_gz = gzip(&symlink_tar);

    let mut traversal_tar = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut traversal_tar);
        let mut hdr = tar::Header::new_gnu();
        hdr.set_size(1);
        hdr.set_mode(0o644);
        hdr.as_gnu_mut().unwrap().name[..7].copy_from_slice(b"../evil");
        hdr.set_cksum();
        builder.append(&hdr, &b"x"[..]).unwrap();
        builder.finish().unwrap();
    }
    let traversal_gz = gzip(&traversal_tar);
    let broken_bin_gz = build_test_tar_gz(&[("wrq", b"#!/bin/sh\nexit 1\n")]);
    let no_bin_gz = build_test_tar_gz(&[("ui/index.html", b"hi")]);

    let bundles = [
        ("symlink", symlink_gz, "non-regular entry"),
        ("traversal", traversal_gz, "unsafe path"),
        ("broken", broken_bin_gz, "wrq version --check"),
        ("nobin", no_bin_gz, "missing `wrq` binary"),
    ];
    let payloads: Vec<(String, String, Vec<u8>)> = bundles
        .iter()
        .map(|(slug, gz, _)| ((*slug).to_owned(), sha256_of(gz), gz.clone()))
        .collect();

    let fixture = FixtureServer::start(move |req, base| {
        let url = req.url().to_owned();
        let asset = "wrqd-v0.1.0-x86_64-unknown-linux-gnu.tar.gz";
        for (slug, sha, gz) in &payloads {
            if url == format!("/repos/martynovs/{slug}/releases/latest") {
                let body = release_json(
                    asset,
                    &format!("{base}/dl/{slug}.tar.gz"),
                    &format!("{base}/dl/{slug}-sums"),
                    COMMIT,
                );
                req.respond(Response::from_string(body)).unwrap();
                return;
            } else if url == format!("/dl/{slug}-sums") {
                req.respond(Response::from_string(format!("{sha}  {asset}\n")))
                    .unwrap();
                return;
            } else if url == format!("/dl/{slug}.tar.gz") {
                req.respond(Response::from_data(gz.clone())).unwrap();
                return;
            }
        }
    });

    for (slug, _, expected) in bundles {
        let repo_url = format!("{}/martynovs/{slug}", fixture.base);
        let cfg = config_for(repo_url.clone(), PathBuf::new());
        let build = test_build(&repo_url, COMMIT, VERSION);
        let err = stage_release_candidate_for_arch(dir.path(), slug, &build, &cfg, "x86_64")
            .unwrap_err()
            .to_string();
        assert!(err.contains(expected), "{slug}: {err}");
    }
}

fn read_http_request(stream: &std::net::TcpStream) -> String {
    use std::io::{BufRead, BufReader};
    let mut req = String::new();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        req.push_str(&line);
    }
    req
}

fn serve_raw(listener: &std::net::TcpListener, head: &str, body: &[u8]) -> String {
    let (mut stream, _) = listener.accept().unwrap();
    let req = read_http_request(&stream);
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    req
}

#[test]
fn http_get_asset_resumes_truncated_downloads_with_range_and_validates_headers() {
    use std::net::TcpListener;

    let payload: Vec<u8> = (0..3000u32)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let total = payload.len();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let payload_bg = payload.clone();
    let handle = thread::spawn(move || {
        // 1. Resume: 503 transient -> 200 early EOF -> 206 short sub-range -> 206 complete.
        let r0 = serve_raw(
            &listener,
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            b"",
        );
        assert!(r0.contains("Accept-Encoding: identity"), "{r0}");
        let ok_head =
            format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n");
        let _ = serve_raw(&listener, &ok_head, &payload_bg[..1000]);
        let r2 = serve_raw(
            &listener,
            &format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1000-1999/{total}\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n"),
            &payload_bg[1000..2000],
        );
        assert!(r2.contains("Range: bytes=1000-"), "{r2}");
        let r3 = serve_raw(
            &listener,
            &format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 2000-{}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                total - 1,
                total - 2000
            ),
            &payload_bg[2000..total],
        );
        assert!(r3.contains("Range: bytes=2000-"), "{r3}");
        // 2. Bad Content-Range mismatch on 206 after truncated 200.
        let _ = serve_raw(&listener, &ok_head, &payload_bg[..100]);
        let _ = serve_raw(
            &listener,
            &format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-99/{total}\r\nContent-Length: 100\r\nConnection: close\r\n\r\n"),
            b"",
        );
        // 3. Exhausted attempts when every chunk is truncated.
        for _ in 0..8 {
            let _ = serve_raw(&listener, &ok_head, &payload_bg[..10]);
        }
        // 4. Fatal 404 fails immediately on a single request without retrying.
        let _ = serve_raw(
            &listener,
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            b"",
        );
    });

    let url = format!("http://{addr}/asset.tar.gz");
    assert_eq!(
        http_get_asset(&url, Duration::from_secs(5), total + 1024).unwrap(),
        payload
    );
    let bad_range = http_get_asset(&url, Duration::from_secs(5), total + 1024)
        .unwrap_err()
        .to_string();
    assert!(bad_range.contains("Content-Range"), "{bad_range}");
    let truncated = http_get_asset(&url, Duration::from_secs(5), total + 1024)
        .unwrap_err()
        .to_string();
    assert!(
        truncated.contains("closed before all bytes") || truncated.contains("truncated"),
        "{truncated}"
    );
    let not_found = http_get_asset(&url, Duration::from_secs(5), total + 1024)
        .unwrap_err()
        .to_string();
    assert!(not_found.contains("404"), "{not_found}");
    handle.join().unwrap();
}
