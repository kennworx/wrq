use crate::download::{client_binary, ChecksumCache, DownloadError};
use crate::http_tests::Fixture;
use sha2::{Digest, Sha256};
use std::{os::unix::fs::PermissionsExt, path::Path};

fn expected_checksum(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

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

    let sum = expected_checksum(&bytes);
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

#[test]
fn repeated_checksum_skips_reading_until_the_open_file_changes() {
    use std::{fs::File, io::Seek, time::SystemTime};

    let cache = ChecksumCache::default();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("wrq");
    std::fs::write(&path, b"first").unwrap();
    let open = || File::open(&path);
    assert_eq!(cache.get(open).unwrap(), expected_checksum(b"first"));

    // Duplicated descriptors share their offset. A cache hit must not scan the file.
    let mut probe = open().unwrap();
    assert_eq!(
        cache.get(|| probe.try_clone()).unwrap(),
        expected_checksum(b"first")
    );
    assert_eq!(probe.stream_position().unwrap(), 0);

    std::fs::write(&path, b"other").unwrap();
    open()
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH)
        .unwrap();
    assert_eq!(cache.get(open).unwrap(), expected_checksum(b"other"));

    let replacement = dir.path().join("next");
    std::fs::write(&replacement, b"third").unwrap();
    File::open(&replacement)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH)
        .unwrap();
    std::fs::rename(replacement, &path).unwrap();
    assert_eq!(cache.get(open).unwrap(), expected_checksum(b"third"));
}

#[test]
fn checksum_retries_the_current_binary_after_a_change_during_hashing() {
    use std::fs;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let image = dir.path().join("image-wrq");
    let replacement = dir.path().join("next");
    let version = crate::running_version();
    let path = crate::binary_of(dir.path(), &version);
    fs::write(&image, b"image").unwrap();
    fs::write(&replacement, b"replacement").unwrap();

    // Mutate after the first read but before checking the currently selected binary.
    let during_hash = |change: &dyn Fn() -> std::io::Result<()>| {
        place_client(dir.path(), &version, b"original");
        let mut opens = 0;
        ChecksumCache::default()
            .get(|| {
                opens += 1;
                if opens == 2 {
                    change()?;
                }
                client_binary(dir.path(), &image).map(|(_, file)| file)
            })
            .unwrap()
    };
    assert_eq!(
        during_hash(&|| fs::rename(&replacement, &path)),
        expected_checksum(b"replacement")
    );
    assert_eq!(
        during_hash(&|| fs::write(&path, b"after rewrite")),
        expected_checksum(b"after rewrite")
    );
    assert_eq!(
        during_hash(&|| fs::remove_file(&path)),
        expected_checksum(b"image")
    );
}

#[test]
fn continued_changes_stop_after_one_retry_without_publishing_a_stale_checksum() {
    use std::fs::{self, File};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("wrq");
    let cache = ChecksumCache::default();
    let mut versions = ["a", "bb", "ccc"].into_iter();
    let sum = cache.get(|| {
        fs::write(&path, versions.next().expect("only one retry"))?;
        File::open(&path)
    });
    assert_eq!(sum, Err(DownloadError::Changed));
    assert_eq!(
        cache.get(|| File::open(&path)).unwrap(),
        expected_checksum(b"ccc")
    );
}

#[test]
fn failed_checksum_read_does_not_cache_partial_results() {
    let cache = ChecksumCache::default();
    let mut file = tempfile::NamedTempFile::new_in("../../tmp").unwrap();
    std::io::Write::write_all(&mut file, b"client").unwrap();
    let write_only = || std::fs::File::options().write(true).open(file.path());
    assert_eq!(cache.get(write_only), Err(DownloadError::Read));
    assert_eq!(
        cache.get(|| file.reopen()).unwrap(),
        expected_checksum(b"client")
    );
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
    let expected = expected_checksum(b"replacement client");
    let (status, version) = fixture.get("/api/v1/client/version");
    assert_eq!(status, 200);
    assert_eq!(version["runner_sha256"], expected);
    let (_, headers, _) = fixture.raw("GET", "/download/wrq.sha256");
    assert_eq!(
        header(&headers, "X-Wrq-Client-Identity"),
        Some(expected.as_str())
    );
}

#[test]
fn conditional_download_keeps_the_bytes_hashed_before_an_in_place_rewrite() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let original = b"original client";
    place_client(root.path(), &crate::running_version(), original);
    let identity = expected_checksum(original);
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
fn an_unreadable_client_is_not_a_missing_client() {
    let fixture = Fixture::with_state(|_| {});
    let binary = crate::binary_of(fixture.root.path(), &crate::running_version());
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    // A symlink loop fails to open even when the tests run as root.
    std::os::unix::fs::symlink(&binary, &binary).unwrap();
    for path in ["/download/wrq", "/download/wrq.sha256"] {
        assert_eq!(fixture.raw("GET", path).0, 500);
    }
}

#[test]
fn the_images_own_client_is_served_when_the_volume_has_none_of_the_running_version() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let image = root.path().join("image-wrq");
    assert_eq!(
        client_binary(root.path(), &image).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    std::fs::write(&image, b"image").unwrap();
    assert_eq!(client_binary(root.path(), &image).unwrap().0, image);
    place_client(root.path(), &crate::running_version(), b"volume");
    assert_eq!(
        client_binary(root.path(), &image).unwrap().0,
        crate::binary_of(root.path(), &crate::running_version())
    );
}
