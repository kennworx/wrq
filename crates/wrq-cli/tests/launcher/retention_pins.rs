// The 8de3839a daily rule, over this fixture's complete single-digit version directories:
// keep the newest three, the running version, and the initial launcher selection. No markers.
fn mixed_retention_volume(root: &std::path::Path, pin_aware: bool) {
    let protocol = wrq_core::PROTOCOL_VERSION;
    version(root, "1.0.0", protocol, "exit 33");
    let good = format!(
        r#"if [ "$1" = version ]; then
    printf '%s\n' '{{"protocol":{protocol},"ledger_schema":1,"retention_pins":true}}'
    exit 0
fi
ready; printf '%s/%s' "$WRQ_LAUNCHER_VERSION" "$WRQ_LAUNCHER_PROTOCOL"; exit 23"#
    );
    version(
        root,
        "2.0.0",
        protocol,
        if pin_aware { &good } else { "exit 33" },
    );
    version(
        root,
        "3.0.0",
        protocol,
        r#"
[ "$1" != version ] || exit 1
set -- "$WRQ_ROOT"/versions/*/
while [ "$#" -gt 3 ]; do
    dir=${1%/}
    name=${dir##*/}
    if [ -n "$WRQ_LAUNCHER_VERSION" ] && [ "$name" != "$WRQ_VERSION" ] && [ "$name" != "$WRQ_LAUNCHER_VERSION" ]; then
        rm -rf -- "$dir"
    fi
    shift
done
ready; exit 33"#,
    );
    for name in ["4.0.0", "5.0.0", "6.0.0"] {
        version(root, name, protocol, "exit 99");
        fs::write(root.join("versions").join(name).join("failed"), "given up").unwrap();
    }
}

fn start_mixed_retention_volume(root: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", root)
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap()
}

#[test]
fn startup_with_pins_skips_a_newer_legacy_pruner() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    mixed_retention_volume(root, true);
    history(&["2.0.0", "1.0.0"], "", 0).save(root).unwrap();
    let output = start_mixed_retention_volume(root);
    assert!(
        root.join("versions/1.0.0/wrq").is_file(),
        "legacy prune removed the first pin"
    );
    assert!(
        root.join("versions/2.0.0/wrq").is_file(),
        "legacy prune removed the second pin"
    );
    assert_eq!(output.status.code(), Some(23));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("2.0.0/{}", wrq_core::PROTOCOL_VERSION)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("version 3.0.0 skipped: cannot honor known-good build pins"),
        "{stderr}"
    );
}

#[test]
fn startup_with_no_pins_still_starts_the_legacy_pruner() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    mixed_retention_volume(root, true);
    wrq_manager::FallbackHistory::default().save(root).unwrap();
    let output = start_mixed_retention_volume(root);
    assert_eq!(output.status.code(), Some(33));
    assert!(!root.join("versions/1.0.0").exists());
    assert!(!root.join("versions/2.0.0").exists());
}

#[test]
fn startup_with_pins_uses_the_image_when_all_volume_candidates_are_legacy() {
    for damage in [None, Some("DROP TABLE pins"), Some("DELETE FROM pins")] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = dir.path();
        mixed_retention_volume(root, false);
        history(&["2.0.0", "1.0.0"], "", 0).save(root).unwrap();
        if let Some(sql) = damage {
            rusqlite::Connection::open(root.join(wrq_manager::STARTUP_FALLBACK_FILE))
                .unwrap()
                .execute(sql, [])
                .unwrap();
        }
        let output = start_mixed_retention_volume(root);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("from the runner image"), "{stderr}");
        assert!(
            stderr.contains("No such file"),
            "image service must reach its config: {stderr}"
        );
        assert!(root.join("versions/1.0.0/wrq").is_file());
        assert!(root.join("versions/2.0.0/wrq").is_file());
    }
}

#[test]
fn startup_skips_invalid_entries_and_falls_back_after_spawn_failure() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let versions = dir.path().join("versions");
    fs::create_dir_all(versions.join("not-a-version")).unwrap();
    fs::create_dir_all(versions.join("9.0.0")).unwrap();
    version(dir.path(), "8.0.0", wrq_core::PROTOCOL_VERSION, "exit 8");
    fs::set_permissions(
        versions.join("8.0.0/wrq"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    version(dir.path(), "7.0.0", wrq_core::PROTOCOL_VERSION, "exit 7");
    fs::remove_file(versions.join("7.0.0/manifest.toml")).unwrap();
    version(dir.path(), "6.0.0", wrq_core::PROTOCOL_VERSION, "exit 6");
    fs::write(
        versions.join("6.0.0/manifest.toml"),
        format!(
            "version='different'\nprotocol={}\n",
            wrq_core::PROTOCOL_VERSION
        ),
    )
    .unwrap();
    version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "exit 1");
    fs::write(versions.join("1.0.0/wrq"), "#!/no-such-interpreter\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot start version 1.0.0"));
}

#[test]
fn startup_skips_an_unstartable_binary_and_uses_the_next_version() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; exit 23",
    );
    version(dir.path(), "2.0.0", wrq_core::PROTOCOL_VERSION, "exit 0");
    fs::write(
        dir.path().join("versions/2.0.0/wrq"),
        "#!/no-such-interpreter\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(23),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn startup_forwards_term_and_reaps_the_selected_version() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "trap 'exit 42' TERM; echo ready; while :; do read line || :; done",
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "ready\n");
    assert!(Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap()
        .success());
    assert_eq!(child.wait().unwrap().code(), Some(42));
    assert!(!dir.path().join("versions/1.0.0/bad").exists());
}
