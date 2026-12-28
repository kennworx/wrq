use crate::http_tls_cache::{cache_path, load_roots};
use std::cell::Cell;

#[test]
fn cached_roots_skip_the_loader_and_invalid_cache_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("roots.json");
    let calls = Cell::new(0);
    let load = || {
        calls.set(calls.get() + 1);
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(
                include_bytes!("../../../tests/fixtures/tls/server.der")
                    .to_vec()
                    .into(),
            )
            .unwrap();
        roots
    };
    let first = load_roots(Some(&path), load);
    assert!(!first.is_empty());
    assert_eq!(calls.get(), 1);
    let cached = load_roots(Some(&path), load);
    assert_eq!(cached.roots, first.roots);
    assert_eq!(calls.get(), 1);
    std::fs::write(&path, b"corrupt").unwrap();
    let recovered = load_roots(Some(&path), load);
    assert_eq!(recovered.roots, first.roots);
    assert_eq!(calls.get(), 2);
    let mut cache: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    cache["anchors"][0]["subject"] = "broken".into();
    std::fs::write(&path, serde_json::to_vec(&cache).unwrap()).unwrap();
    assert_eq!(load_roots(Some(&path), load).roots, first.roots);
    assert_eq!(calls.get(), 3);
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(86401))
        .unwrap();
    assert_eq!(load_roots(Some(&path), load).roots, first.roots);
    assert_eq!(calls.get(), 4);
    assert_eq!(load_roots(None, load).roots, first.roots);
    assert_eq!(calls.get(), 5);
    let invalid_path = dir.path().join("missing").join("roots.json");
    std::fs::write(dir.path().join("missing"), "not a directory").unwrap();
    assert_eq!(load_roots(Some(&invalid_path), load).roots, first.roots);
    assert_eq!(calls.get(), 6);
    let empty = dir.path().join("empty.json");
    assert!(load_roots(Some(&empty), rustls::RootCertStore::empty).is_empty());
    assert!(!empty.exists());
}

#[test]
fn explicit_certificate_store_disables_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("XDG_CACHE_HOME", dir.path());
    std::env::remove_var("SSL_CERT_FILE");
    std::env::remove_var("SSL_CERT_DIR");
    assert_eq!(cache_path(), Some(dir.path().join("wrq/tls-roots-v1.json")));
    std::env::set_var("SSL_CERT_FILE", "custom.pem");
    assert_eq!(cache_path(), None);
    std::env::remove_var("SSL_CERT_FILE");
    std::env::set_var("SSL_CERT_DIR", "custom");
    assert_eq!(cache_path(), None);
    std::env::remove_var("SSL_CERT_DIR");
    std::env::set_var("XDG_CACHE_HOME", "relative");
    std::env::set_var("HOME", dir.path());
    #[cfg(target_os = "macos")]
    let expected = dir.path().join("Library/Caches/wrq/tls-roots-v1.json");
    #[cfg(not(target_os = "macos"))]
    let expected = dir.path().join(".cache/wrq/tls-roots-v1.json");
    assert_eq!(cache_path(), Some(expected));
    std::env::remove_var("HOME");
    assert_eq!(cache_path(), None);
}
