#[test]
fn startup_is_ready_before_recording_a_slow_large_image_inventory() {
    let fake = wrq_runner::MockSocketServer::start();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/slow-inventory.sh");
    let fixture = Fixture::start(
        TWO_CPUS,
        "8",
        &[("WRQ_TEST_SLOW_INVENTORY", script.to_str().unwrap())],
        Some(fake),
        Some(Instant::now() + Duration::from_secs(6)),
    );
    let root = fixture.root().join("state");
    let version = wrq_manager::running_version();
    let record = root.join(format!("versions/{version}.sqlite"));
    Fixture::wait_for(&root.join("inventory-entered"));
    assert!(!record.exists());
    let error = wrq_runner::retention_records(&root, &[version])
        .err()
        .unwrap();
    assert!(error.to_string().contains("skipped=no-record"), "{error}");
    let version_text = || {
        let output = fixture.cmd(&["version", "--runner"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    loop {
        let text = version_text();
        assert!(text.contains("startup: service up, since "), "{text}");
        if text.contains("in progress (batch 1 of 30)") {
            break;
        }
        assert!(
            Instant::now() < fixture.scenario_deadline.unwrap(),
            "{text}"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }

    let next = fixture.place_version("999.0.0");
    assert!(fixture.cmd(&["reload"]).output().unwrap().status.success());
    assert!(version_text().contains("in progress"));
    assert_ne!(fixture.running_binary(), next);
    fs::write(root.join("inventory-release"), "").unwrap();
    fixture.wait_running_binary(&next);
    // This process runs outside a launcher container, so its record cannot be published.
    assert!(!record.exists());
    let calls = fs::read_to_string(root.join("inventory-calls")).unwrap();
    let sizes: Vec<usize> = calls.lines().map(|line| line.parse().unwrap()).collect();
    assert_eq!(sizes, vec![100; 30]);
    let log = loop {
        let log = fs::read_to_string(root.join("startup.log")).unwrap();
        if log.contains("record configured images after service up: failed after ") {
            break log;
        }
        assert!(Instant::now() < fixture.scenario_deadline.unwrap(), "{log}");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    };
    assert!(
        log.find("ledger open") < log.find("record configured images after service up"),
        "{log}"
    );
    for batch in 1..=30 {
        assert!(log.contains(&format!("batch {batch} of 30)")), "{log}");
    }
}

#[test]
fn startup_reports_only_the_first_id_of_a_twice_failed_batch() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/slow-inventory.sh");
    let fixture = Fixture::start(
        TWO_CPUS,
        "8",
        &[
            ("WRQ_TEST_SLOW_INVENTORY", script.to_str().unwrap()),
            ("WRQ_TEST_INVENTORY_FAIL", "yes"),
        ],
        Some(wrq_runner::MockSocketServer::start()),
        Some(Instant::now() + Duration::from_secs(4)),
    );
    let root = fixture.root().join("state");
    fs::write(root.join("inventory-release"), "").unwrap();
    let first = format!("sha256:{:064}", 101);
    let second = format!("sha256:{:064}", 102);
    let log = loop {
        let log = fs::read_to_string(root.join("startup.log")).unwrap();
        if log.contains("failed after") {
            break log;
        }
        assert!(Instant::now() < fixture.scenario_deadline.unwrap(), "{log}");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    };
    assert!(
        log.contains(&format!("batch 2 of 30 (first ID {first})")),
        "{log}"
    );
    assert!(!log.contains(&second), "{log}");
    assert_eq!(
        fs::read_to_string(root.join("inventory-calls")).unwrap(),
        "100\n100\n100\n"
    );
    assert!(!root
        .join(format!("versions/{}.sqlite", wrq_manager::running_version()))
        .exists());
}

#[test]
fn runner_version_shows_the_startup_step() {
    let fixture = Fixture::with_env(TWO_CPUS, "8", &[]);
    let version = fixture.cmd(&["version", "--runner"]).output().unwrap();
    assert!(version.status.success(), "{version:?}");
    let text = String::from_utf8(version.stdout).unwrap();
    assert!(text.contains("startup: service up, since "), "{text}");
}

#[test]
fn rejected_second_start_preserves_the_lock_holders_startup_report() {
    let fixture = Fixture::with_env(TWO_CPUS, "8", &[]);
    let root = fixture.root().join("state");
    let report = || {
        let evidence = Command::new(env!("CARGO_BIN_EXE_wrqd"))
            .arg("--startup-evidence")
            .env("WRQ_ROOT", &root)
            .output()
            .unwrap();
        assert!(evidence.status.success(), "{evidence:?}");
        let mut report: wrq_manager::Startup = serde_json::from_slice(&evidence.stdout).unwrap();
        assert_eq!(report.step, "service up");
        report.image_recording = None;
        report
    };
    let original = report();
    let version = || fixture.cmd(&["version", "--runner"]).output().unwrap();
    let before = version();
    assert!(before.status.success(), "{before:?}");
    assert!(String::from_utf8_lossy(&before.stdout).contains("startup: service up"));
    let rejected = fixture
        .cmd(&["serve", "--config", "host.toml"])
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(70), "{rejected:?}");
    assert!(String::from_utf8_lossy(&rejected.stderr)
        .contains("another coordinator owns this state directory"));
    assert_eq!(report(), original);
    let after = version();
    assert!(after.status.success(), "{after:?}");
    assert!(String::from_utf8_lossy(&after.stdout).contains("startup: service up"));
}

/// An older launcher without a selected-version identity cannot authorize build pruning.
#[test]
fn a_version_without_launcher_identity_does_not_prune_old_builds() {
    let fixture = Fixture::with_env(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
        "8",
        &[("WRQ_READY_SECS", "2"), ("WRQ_LAUNCHER_PROTOCOL", "5")],
    );
    for n in 1..=5 {
        fixture.place_version(&format!("999.0.{n}"));
    }
    let newest = fixture.root().join("state/versions/999.0.5/wrq");
    let reloaded = fixture.cmd(&["reload"]).output().unwrap();
    assert!(reloaded.status.success());
    fixture.wait_running_binary(&newest);
    let versions = fixture.root().join("state/versions");
    wrq_runner::clock::sleep_blocking(Duration::from_millis(2200));
    for n in 1..=5 {
        assert!(
            versions.join(format!("999.0.{n}")).exists(),
            "{}",
            fixture.log()
        );
    }
}
