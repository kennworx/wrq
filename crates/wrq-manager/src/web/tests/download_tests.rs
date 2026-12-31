use crate::http_tests::Fixture;
use sha2::{Digest, Sha256};
use std::{os::unix::fs::PermissionsExt, path::Path};

fn place_client(root: &Path, version: &str, bytes: &[u8]) {
    let binary = crate::binary_of(root, version);
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    std::fs::write(&binary, bytes).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

// r[verify api.download-identity]
#[test]
fn the_runner_serves_the_client_of_the_version_it_runs_with_its_checksum() {
    let fixture = Fixture::with_state(|_| {});
    let version = crate::running_version();
    let bytes = b"\x7fELF the client".repeat(1000);
    place_client(fixture.root.path(), &version, &bytes);
    // A newer version sitting in the volume is not the one running, so it is not served.
    place_client(fixture.root.path(), "999.0.0", b"newer, not running");

    let (status, headers, body) = fixture.raw("GET", "/download/wrq");
    assert_eq!(status, 200);
    assert_eq!(body, bytes);
    assert_eq!(header(&headers, "X-Wrq-Version"), Some(version.as_str()));
    assert_eq!(
        header(&headers, "Content-Length"),
        Some(bytes.len().to_string().as_str())
    );

    let sum = format!("{:x}", Sha256::digest(&bytes));
    let (status, headers, body) = fixture.raw("GET", "/download/wrq.sha256");
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8(body).unwrap(), format!("{sum}  wrq\n"));
    assert_eq!(header(&headers, "X-Wrq-Version"), Some(version.as_str()));
    assert_eq!(
        header(&headers, "X-Wrq-Client-Identity"),
        Some(sum.as_str())
    );
    let (status, _, body) = fixture.raw("GET", &format!("/download/wrq?identity={sum}"));
    assert_eq!(status, 200);
    assert_eq!(body, bytes);
}

// r[verify api.download-identity]
#[test]
fn checksum_and_download_stay_consistent_when_the_version_file_changes() {
    let fixture = Fixture::with_state(|_| {});
    let version = crate::running_version();
    place_client(fixture.root.path(), &version, b"first client");
    let (_, headers, _) = fixture.raw("GET", "/download/wrq.sha256");
    let identity = header(&headers, "X-Wrq-Client-Identity").unwrap();
    place_client(fixture.root.path(), &version, b"replacement client");
    let (status, _, _) = fixture.raw("GET", &format!("/download/wrq?identity={identity}"));
    assert_eq!(status, 412);
}

#[test]
fn conditional_download_keeps_the_bytes_hashed_before_an_in_place_rewrite() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let original = b"original client";
    place_client(root.path(), &crate::running_version(), original);
    let identity = format!("{:x}", Sha256::digest(original));
    let reply =
        crate::download::reply(&format!("/download/wrq?identity={identity}"), root.path()).unwrap();
    assert_eq!(reply.status().as_u16(), 200);
    place_client(root.path(), &crate::running_version(), b"rewritten client");
    let body = wrq_runner::io_runtime()
        .block_on(axum::body::to_bytes(reply.into_body(), 4096))
        .unwrap();
    assert_eq!(body.as_ref(), original);
}

#[test]
fn the_download_routes_need_no_secret_and_only_read() {
    let fixture = Fixture::with_state(|_| {});
    place_client(fixture.root.path(), &crate::running_version(), b"client");
    assert_eq!(fixture.raw("POST", "/download/wrq").0, 405);
    assert_eq!(fixture.raw("GET", "/download/other").0, 404);
}

// r[verify api.download-identity]
#[test]
fn without_a_client_binary_the_download_is_not_found() {
    let fixture = Fixture::with_state(|_| {});
    for path in ["/download/wrq", "/download/wrq.sha256"] {
        let (status, _, body) = fixture.raw("GET", path);
        assert_eq!(status, 404, "{path}");
        assert!(String::from_utf8(body).unwrap().contains("no client"));
    }
}

#[test]
fn the_images_own_client_is_served_when_the_volume_has_none_of_the_running_version() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let image = root.path().join("image-wrq");
    assert_eq!(crate::download::client_binary(root.path(), &image), None);
    std::fs::write(&image, b"image").unwrap();
    assert_eq!(
        crate::download::client_binary(root.path(), &image),
        Some(image.clone())
    );
    place_client(root.path(), &crate::running_version(), b"volume");
    assert_eq!(
        crate::download::client_binary(root.path(), &image),
        Some(crate::binary_of(root.path(), &crate::running_version()))
    );
}
