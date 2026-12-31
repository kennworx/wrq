#[test]
fn handover_reload_save_failure_rolls_back_and_can_retry() {
    use wrq_manager::HANDOVER_PENDING;
    let fixture = Fixture::with_env(
        TWO_CPUS,
        "8",
        &[
            ("WRQ_STARTUP_TOKEN", "fixture"),
            ("WRQ_HANDOVER_SUPPORTED", "1"),
        ],
    );
    let predecessor = fixture.running_binary();
    let target = fixture.place_version("999.0.0");
    let db = rusqlite::Connection::open(fixture.root().join("state/state.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_reload BEFORE INSERT ON ledger_state BEGIN SELECT RAISE(ABORT, 'reload fixture fault'); END;").unwrap();
    fs::write(
        fixture.root().join("host.toml"),
        TWO_CPUS.replace("2GiB", "4GiB"),
    )
    .unwrap();

    Fixture::signal(&fixture.server, "-HUP");
    let started = Instant::now();
    while !fixture.log().contains("host config reload failed") {
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{}",
            fixture.log()
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    assert!(!target.with_file_name(HANDOVER_PENDING).exists());
    assert_eq!(fixture.running_binary(), predecessor);

    let reload = || fixture.cmd(&["reload"]).output().unwrap();
    let refused = reload();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("reload fixture fault"),
        "{refused:?}"
    );
    assert!(!target.with_file_name(HANDOVER_PENDING).exists());
    fixture.wait_running_binary(&predecessor);

    db.execute_batch("DROP TRIGGER refuse_reload").unwrap();
    let retried = reload();
    assert!(retried.status.success(), "{retried:?}");
    fixture.wait_running_binary(&target);
}

#[test]
fn handover_exec_refuses_an_unpublishable_record_and_records_exec_failure() {
    for obstructed in [true, false] {
        let mut fixture = Fixture::with_env(
            Fixture::DEFAULT_HOST,
            "8",
            &[
                ("WRQ_STARTUP_TOKEN", "fixture"),
                ("WRQ_HANDOVER_SUPPORTED", "1"),
            ],
        );
        let root = fixture.root().join("state");
        let binary = fixture.place_version("999.0.0");
        let record = root.join("handover.json");
        if obstructed {
            fs::create_dir(&record).unwrap();
        } else {
            // Pass the check, then leave no executable for the switch itself.
            fs::remove_file(&binary).unwrap();
            fs::write(
                &binary,
                format!(
                    "#!/bin/sh\nrm -- \"$0\"\nprintf '%s\\n' '{}'\n",
                    wrq_manager::check_line()
                ),
            )
            .unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(fixture.cmd(&["reload"]).output().unwrap().status.success());
        assert!(!fixture.server.wait().unwrap().success());
        if obstructed {
            assert!(fixture.log().contains("cannot publish handover.json"));
            assert!(binary.is_file());
            let fallback = fixture.place_version("1.0.0");
            fs::remove_file(&fallback).unwrap();
            fs::write(&fallback, r#"#!/bin/sh
printf '{"pid":%s,"token":"%s","version":"1.0.0","step":"service up","since":"1970-01-01T00:00:00.001Z"}' "$$" "$WRQ_STARTUP_TOKEN" > "$WRQ_ROOT/fallback.tmp"
mv "$WRQ_ROOT/fallback.tmp" "$WRQ_ROOT/startup.json"
exit 37
"#).unwrap();
            fs::set_permissions(&fallback, fs::Permissions::from_mode(0o755)).unwrap();
            // Simulate the unit restarting the launcher after the predecessor exits.
            let output = fixture
                .cmd(&["serve", "--config", "missing-config"])
                .env_remove("WRQ_LAUNCHER_CHILD")
                .output()
                .unwrap();
            let log = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(37), "{log}");
            assert!(!log.contains("starting version 999.0.0"), "{log}");
        } else {
            let record = wrq_manager::Handover::read(&root).unwrap().pop().unwrap();
            assert_eq!(record.target, "999.0.0");
            assert!(record
                .exec_failed
                .unwrap()
                .contains("cannot start version 999.0.0"));
            assert!(binary.with_file_name("failed").is_file());
        }
        fixture.start_server(); // Fixture teardown expects a running service.
    }
}

/// A refused version and one that never becomes ready both leave a running container job alone:
/// the same container, still running, after each.
#[test]
fn docker_refused_and_rolled_back_versions_keep_the_running_job() {
    let fixture = Fixture::with_env(
        &format!("{TWO_CPUS}\n[disk]\nmin_free='1MiB'\nmin_free_percent=0"),
        "8",
        &[("WRQ_READY_SECS", "0")],
    );
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let id = fixture.submit();
    fixture.wait_running(&id);
    let containers = fixture.job_containers();
    let before = fixture.running_binary();

    let refused = fixture.place_version("998.0.0");
    fs::write(
        refused.with_file_name("manifest.toml"),
        "version = '998.0.0'\nprotocol = 99\nledger_schema = 1\n",
    )
    .unwrap();
    assert_eq!(
        fixture.cmd(&["reload"]).output().unwrap().status.code(),
        Some(64)
    );
    assert_eq!(fixture.running_binary(), before);
    assert_eq!(fixture.phase(&id), "Running");
    fs::remove_dir_all(refused.parent().unwrap()).unwrap();

    let unready = fixture.place_version("999.0.0");
    fs::write(fixture.root().join("state/block-switch-recovery"), "").unwrap();
    assert!(fixture.cmd(&["reload"]).output().unwrap().status.success());
    Fixture::wait_for(&unready.with_file_name("failed"));
    fixture.wait_running_binary(&before);
    assert_eq!(fixture.phase(&id), "Running");
    assert_eq!(fixture.job_containers(), containers);
}
