#[test]
fn translates_paths_between_the_runner_and_engine() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "mount-test",
            "-v",
            "/engine/state:/runner",
            "alpine"
        ])
        .code,
        0
    );
    std::env::set_var("WRQ_RUNNER_CONTAINER", "mount-test");
    assert_eq!(
        translate(
            &runner_mounts().unwrap(),
            Path::new("/runner/ci"),
            "Destination",
            "Source"
        ),
        Path::new("/engine/state/ci")
    );
    assert_eq!(
        engine_bind_source(Path::new("/runner/attempt/tools-bin")).unwrap(),
        Path::new("/engine/state/attempt/tools-bin")
    );
    assert!(engine_bind_source(Path::new("/missing/tools-bin")).is_err());
    std::env::remove_var("WRQ_RUNNER_CONTAINER");
    assert_eq!(fake.docker(&["rm", "mount-test"]).code, 0);
    let mounts = vec![
        serde_json::json!({"Source":"/engine/data","Destination":"/runner"}),
        serde_json::json!({"Source":"/engine/nested","Destination":"/runner/state"}),
        serde_json::json!({"Source":"/engine/api","Destination":"/api"}),
        Value::Null,
    ];
    assert_eq!(
        translate(
            &mounts,
            Path::new("/runner/state/ci"),
            "Destination",
            "Source"
        ),
        Path::new("/engine/nested/ci")
    );
    assert_eq!(
        translate(&mounts, Path::new("/engine/api"), "Source", "Destination"),
        Path::new("/api")
    );
}

// r[verify ci.mount-policy]
#[test]
fn enforce_github_policy_rejects_case_folded_binds_and_mounts() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let policy = GithubProxyPolicy {
        valid_volumes: vec!["allowed-vol".into()],
        gitlab_project_id: None,
    };
    fs::write(
        dir.path().join(GITHUB_POLICY),
        serde_json::to_vec(&policy).unwrap(),
    )
    .unwrap();

    // Case-folded Binds bypasses must be rejected.
    assert!(enforce_github_policy(dir.path(), &serde_json::json!({"binds": ["/:/host"]})).is_err());
    assert!(enforce_github_policy(dir.path(), &serde_json::json!({"bInDs": "not-array"})).is_err());
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"binds": ["allowed-vol:/data"]})
    )
    .is_ok());
    assert!(enforce_github_policy(dir.path(), &serde_json::json!({"binds": null})).is_ok());

    // Case-folded Mounts, Type, Source, and duplicate keys must be rejected.
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"mounts": [{"type": "bind", "source": "/", "target": "/host"}]})
    )
    .is_err());
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"MoUnTs": [{"TYPE": "volume", "source": "other-vol"}]})
    )
    .is_err());
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"mounts": [{"Type": "volume", "type": "bind"}]})
    )
    .is_err());
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"mounts": [{"Type": null, "type": "volume"}]})
    )
    .is_err());
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"mounts": [{"type": "image", "source": "alpine"}]})
    )
    .is_err());
    assert!(enforce_github_policy(dir.path(), &serde_json::json!({"mounts": [{}]})).is_err());
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"mounts": [{"type": "tmpfs"}]})
    )
    .is_ok());
    assert!(
        enforce_github_policy(dir.path(), &serde_json::json!({"mounts": [{"type": 123}]})).is_err()
    );
    assert!(enforce_github_policy(dir.path(), &serde_json::json!({"mounts": "bad"})).is_err());
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"mounts": [{"type": "volume", "source": "allowed-vol"}]})
    )
    .is_ok());
    assert!(enforce_github_policy(dir.path(), &serde_json::json!({"mounts": null})).is_ok());
}

// r[verify ci.placement-ca]
#[test]
fn write_ci_ca_cert_writes_readable_pem_and_rejects_invalid_id() {
    use std::os::unix::fs::PermissionsExt as _;
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    let pem = b"-----BEGIN CERTIFICATE-----\nTEST\n-----END CERTIFICATE-----\n";
    let path = runner.write_ci_ca_cert("ci-1234", pem).unwrap();
    assert_eq!(fs::read(&path).unwrap(), pem);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o644
    );
    assert!(runner.write_ci_ca_cert("../bad", pem).is_err());
}
