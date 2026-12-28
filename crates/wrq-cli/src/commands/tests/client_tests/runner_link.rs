#[test]
fn parse_hex_sha256_validates_length_and_hex() {
    let ok = crate::client::parse_hex_sha256(
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    )
    .unwrap();
    assert_eq!(ok[0], 0x01);
    assert_eq!(ok[7], 0xef);
    crate::client::parse_hex_sha256("abcd").unwrap_err();
    crate::client::parse_hex_sha256(
        "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
    )
    .unwrap_err();
}

#[test]
fn resolve_quic_auth_token_reads_podman_secret_file() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let secret = dir.path().join("wrq-runner-token");
    std::fs::write(&secret, "  podman-secret-value\n").unwrap();
    assert_eq!(
        crate::client::resolve_quic_auth_token(Some(&secret), None, None, "--manager").unwrap(),
        "podman-secret-value"
    );
    let empty = dir.path().join("empty");
    std::fs::write(&empty, "  \n").unwrap();
    crate::client::resolve_quic_auth_token(Some(&empty), None, None, "--manager").unwrap_err();
    crate::client::resolve_quic_auth_token(
        Some(&dir.path().join("missing")),
        None,
        None,
        "--manager",
    )
    .unwrap_err();
    crate::client::resolve_quic_auth_token(None, Some("secret/wrq/runner"), None, "--manager")
        .unwrap_err();
    assert_eq!(
        crate::client::resolve_quic_auth_token(None, None, Some("inline-tok"), "--manager")
            .unwrap(),
        "inline-tok"
    );
    crate::client::resolve_quic_auth_token(None, None, None, "--manager").unwrap_err();
}

#[test]
fn resolve_host_and_socket_addr_support_flags_and_env() {
    assert_eq!(
        crate::client::resolve_host(Some("node2"), false).unwrap(),
        "node2"
    );
    assert_eq!(crate::client::resolve_host(None, true).unwrap(), "local");
    crate::client::resolve_host(None, false).unwrap_err();
    crate::client::resolve_host(Some("  "), false).unwrap_err();

    let addr: std::net::SocketAddr = "127.0.0.1:4433".parse().unwrap();
    assert_eq!(
        crate::client::resolve_socket_addr(Some(addr), "WRQ_TEST_UNUSED_ADDR").unwrap(),
        Some(addr)
    );
    assert_eq!(
        crate::client::resolve_socket_addr(None, "WRQ_TEST_UNUSED_ADDR").unwrap(),
        None
    );
    assert_eq!(
        crate::client::resolve_socket_addr_from(None, Some(" 127.0.0.1:4433 "), "WRQ_MANAGER_ADDR")
            .unwrap(),
        Some(addr)
    );
    crate::client::resolve_socket_addr_from(None, Some("not-an-addr"), "WRQ_MANAGER_ADDR")
        .unwrap_err();
    assert!(crate::client::default_runner_platform().starts_with("linux/"));
}
