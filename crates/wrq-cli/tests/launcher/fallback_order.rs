#[test]
fn interrupted_successive_fallback_keeps_the_committed_predecessor() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    for (name, label) in [
        ("4.0.0", "source"),
        ("3.0.0", "unproven"),
        ("2.0.0", "first"),
        ("1.0.0", "second"),
    ] {
        pin_aware_version(
            root,
            name,
            wrq_core::PROTOCOL_VERSION,
            &format!("ready; echo {label}"),
        );
    }
    fs::write(root.join("versions/4.0.0/failed"), "first decision\n").unwrap();
    fs::write(root.join("startup-fallback.json"), r#"{
        "good":[],
        "fallback":{"source":"2.0.0","target":"1.0.0","message":"second decision","ordering_boundary":"4.0.0"},
        "previous_fallback":{"source":"4.0.0","target":"2.0.0","message":"first decision","ordering_boundary":"4.0.0"}
    }"#).unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config", "not-read-by-launcher"])
            .env("WRQ_ROOT", root)
            .output()
            .unwrap()
    };
    assert_eq!(run().stdout, b"first\n");
    assert_eq!(run().stdout, b"first\n");
    fs::write(root.join("versions/2.0.0/failed"), "second decision\n").unwrap();
    assert_eq!(run().stdout, b"second\n");
}

#[test]
fn successive_fallbacks_keep_the_original_ordering_boundary() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let protocol = wrq_core::PROTOCOL_VERSION;
    for (name, script) in [
        ("4.0.0", "exit 14"),
        ("3.0.0", "ready; echo unproven"),
        ("2.0.0", "exit 12"),
        ("1.0.0", "ready; echo known-good"),
    ] {
        pin_aware_version(root, name, protocol, script);
    }
    fs::write(
        root.join("startup-fallback.json"),
        r#"{"good":["2.0.0","1.0.0"],"failing":"4.0.0","count":2}"#,
    )
    .unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config", "not-read-by-launcher"])
            .env("WRQ_ROOT", root)
            .output()
            .unwrap()
    };
    for _ in 0..2 {
        assert_eq!(run().status.code(), Some(12));
    }
    for _ in 0..2 {
        let output = run();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"known-good\n");
    }
    assert!(root.join("versions/4.0.0/failed").is_file());
    assert!(root.join("versions/2.0.0/failed").is_file());
}

#[test]
fn fallback_preference_survives_a_predecessor_early_exit() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let protocol = wrq_core::PROTOCOL_VERSION;
    pin_aware_version(root, "3.0.0", protocol, "exit 13");
    pin_aware_version(root, "2.0.0", protocol, "ready; echo unproven");
    pin_aware_version(root, "1.0.0", protocol, "if test ! -f \"$WRQ_ROOT/tried\"; then touch \"$WRQ_ROOT/tried\"; exit 14; fi; ready; echo known-good");
    fs::write(
        root.join("startup-fallback.json"),
        r#"{"good":["1.0.0"],"failing":"3.0.0","count":2}"#,
    )
    .unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config", "not-read-by-launcher"])
            .env("WRQ_ROOT", root)
            .output()
            .unwrap()
    };
    assert_eq!(run().status.code(), Some(14));
    let restarted = run();
    assert!(restarted.status.success());
    assert_eq!(restarted.stdout, b"known-good\n");
    let history: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("startup-fallback.json")).unwrap()).unwrap();
    assert_eq!(history["count"], 0);
}

#[test]
fn fallback_preference_requires_the_matching_exclusion() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let protocol = wrq_core::PROTOCOL_VERSION;
    for (name, script) in [
        ("3.0.0", "ready; echo source"),
        ("2.0.0", "ready; echo unproven"),
        ("1.0.0", "ready; echo known-good"),
    ] {
        pin_aware_version(root, name, protocol, script);
    }
    let marker = root.join("versions/3.0.0/failed");
    for (contents, expected) in [
        (None, "source\n"),
        (Some("unrelated\n"), "unproven\n"),
        (Some(""), "unproven\n"),
        (Some("fallback committed\n"), "known-good\n"),
    ] {
        fs::write(
            root.join("startup-fallback.json"),
            r#"{"good":[],"fallback":{"source":"3.0.0","target":"1.0.0","message":"fallback committed","ordering_boundary":"3.0.0"}}"#,
        )
        .unwrap();
        if let Some(contents) = contents {
            fs::write(&marker, contents).unwrap();
        }
        let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config", "not-read-by-launcher"])
            .env("WRQ_ROOT", root)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, expected.as_bytes(), "marker: {contents:?}");
    }
}

#[test]
fn a_bad_predecessor_after_exclusion_cannot_trigger_fallback() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let protocol = wrq_core::PROTOCOL_VERSION;
    pin_aware_version(root, "3.0.0", protocol, "exit 13");
    pin_aware_version(root, "2.0.0", protocol, "ready; echo known-good");
    pin_aware_version(root, "1.0.0", protocol, "ready; echo unproven");
    fs::write(root.join("versions/2.0.0/bad"), "2.0.0\nprevious refusal\n").unwrap();
    fs::write(
        root.join("startup-fallback.json"),
        r#"{"good":["2.0.0"],"failing":"3.0.0","count":2}"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", root)
        .env("WRQ_READY_SECS", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(13), "{stderr}");
    assert!(output.stdout.is_empty());
    assert!(stderr.contains("keeping 3.0.0"), "{stderr}");
    assert!(!root.join("versions/3.0.0/failed").exists());
}

#[test]
fn a_version_that_has_served_exits_with_its_status_without_being_marked_bad() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; exit 37",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "1")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(37));
    assert!(!dir.path().join("versions/1.0.0/bad").exists());
}

#[test]
fn repeated_refusal_without_an_older_good_version_keeps_the_current_version() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    pin_aware_version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "exit 13");
    fs::write(
        dir.path().join("startup-fallback.json"),
        r#"{"good":["0.5.0"],"failing":"1.0.0","count":2}"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(13));
    assert!(
        stderr.contains("keeping 1.0.0: no older known-good version is available"),
        "{stderr}"
    );
    assert!(!dir.path().join("versions/1.0.0/failed").exists());
}

#[test]
fn early_refusal_does_not_wait_for_a_descendant_holding_stderr() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "ready");
    version(
        dir.path(),
        "2.0.0",
        wrq_core::PROTOCOL_VERSION,
        "sleep 4 >/dev/null & echo $! > \"$WRQ_ROOT/pid\"; exit 1",
    );
    let start = std::time::Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "1")
        .output()
        .unwrap();
    let elapsed = start.elapsed();
    let pid = fs::read_to_string(dir.path().join("pid")).unwrap();
    let _status = Command::new("kill").args(["-TERM", pid.trim()]).status();
    assert_eq!(output.status.code(), Some(1));
    assert!(elapsed < std::time::Duration::from_secs(3), "{elapsed:?}");
}

#[test]
fn a_newer_version_allows_retry_of_an_earlier_bad_version() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "exit 11");
    version(
        dir.path(),
        "2.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; echo retried",
    );
    fs::write(dir.path().join("versions/2.0.0/bad"), "2.0.0\nold reason\n").unwrap();
    version(dir.path(), "3.0.0", wrq_core::PROTOCOL_VERSION, "exit 3");
    fs::write(dir.path().join("versions/3.0.0/wrq"), "#!/nonexistent\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "retried\n");
    assert!(!dir.path().join("versions/2.0.0/bad").exists());
}

#[test]
fn startup_skips_versions_given_up_by_a_live_switch_or_staged_for_apply() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; exit 11",
    );
    version(dir.path(), "2.0.0", wrq_core::PROTOCOL_VERSION, "exit 22");
    fs::write(dir.path().join("versions/2.0.0/failed"), "not ready").unwrap();
    version(dir.path(), "3.0.0", wrq_core::PROTOCOL_VERSION, "exit 33");
    fs::write(
        dir.path().join("versions/3.0.0/failed"),
        "staged: not yet applied\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(11));
}

#[test]
fn startup_reports_an_unreadable_versions_path() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(dir.path().join("versions"), "not a directory").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Not a directory"));
}

#[test]
fn startup_propagates_a_child_killed_by_a_signal() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; kill -KILL $$",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(137));
}

#[test]
fn startup_uses_image_when_no_volume_version_is_usable() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "exit 33");
    fs::write(dir.path().join("versions/1.0.0/manifest.toml"), "invalid").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&output.stderr).contains("No such file"));
}
