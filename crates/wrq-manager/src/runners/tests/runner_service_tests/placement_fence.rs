// r[verify cluster.placement-readiness]
#[test]
fn placement_lease_start_refuses_without_a_ready_enforcer() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        wrq_runner::Runner::open(root.path().join("attempts"), Default::default()).unwrap();
    let info = placement_wire_call(root.path(), &runner, "runner-info", serde_json::json!({}));
    assert!(info.get("placement_lease").is_none(), "{info}");
    let calls = fake.calls();
    let reply = placement_wire_call(
        root.path(),
        &runner,
        crate::runner_transport::PLACEMENT_PREPARE,
        serde_json::json!({
            "expected_host": runner.config().host,
            "placement_prepare_instance": runner.instance(),
            "placement_prepare_until": wire_time(crate::service::now() + 60_000)
        }),
    );
    assert_eq!(fake.calls(), calls);
    assert!(
        reply["error"]
            .as_str()
            .unwrap()
            .contains("expiry enforcer is not ready"),
        "{reply}"
    );
    assert!(reply["attempt"].is_null());
}

#[test]
fn placement_lease_restarted_runner_refuses_expired_reports() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let attempts = root.path().join("attempts");
    let runner = wrq_runner::Runner::open(attempts.clone(), Default::default()).unwrap();
    let expiry = root.path().join("placement-expiry");
    fs::create_dir(&expiry).unwrap();
    let record = wrq_runner::Runner::write_placement_lease_fixture(
        &expiry,
        "leased",
        &runner.config().host,
        runner.instance(),
        "/engine",
        1,
    )
    .unwrap();
    drop(runner);
    let runner = wrq_runner::Runner::open(attempts, Default::default()).unwrap();
    for verb in ["runner-poll", "runner-recover"] {
        let reply = placement_wire_call(root.path(), &runner, verb, serde_json::json!({}));
        assert!(
            reply["error"]
                .as_str()
                .unwrap()
                .contains("placement lease expired"),
            "{reply}"
        );
        assert!(reply["attempt"].is_null());
        assert_eq!(reply["safe_to_release"], false);
    }
    wrq_runner::Runner::write_placement_lease_fixture(
        &expiry,
        "leased",
        &runner.config().host,
        "another-instance",
        "/engine",
        crate::service::now() + 60_000,
    )
    .unwrap();
    let reply = placement_wire_call(root.path(), &runner, "runner-poll", serde_json::json!({}));
    assert!(
        reply["error"]
            .as_str()
            .unwrap()
            .contains("placement lease owner mismatch"),
        "{reply}"
    );
    // A read-only history miss needs no evidence about the previous owner's resources.
    let history = placement_wire_call(
        root.path(),
        &runner,
        "runner-recover",
        serde_json::json!({"retention_refresh": true}),
    );
    assert!(history["error"].is_null(), "{history}");
    assert_eq!(history["missing_attempt"], "leased");
    assert_eq!(history["safe_to_release"], false);
    assert_eq!(history["expired"], false);
    assert!(history["attempt"].is_null());
    // An unreadable lease must not be mistaken for a legacy attempt without a lease.
    fs::write(record, "corrupt lease").unwrap();
    let reply = placement_wire_call(root.path(), &runner, "runner-poll", serde_json::json!({}));
    assert!(reply["error"].is_string(), "{reply}");
    assert!(reply["attempt"].is_null());
    assert_eq!(reply["safe_to_release"], false);
}

#[test]
fn placement_history_stays_readable_after_expiry_without_a_live_report() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        wrq_runner::Runner::open(root.path().join("attempts"), Default::default()).unwrap();
    let expiry = root.path().join("placement-expiry");
    fs::create_dir(&expiry).unwrap();
    wrq_runner::Runner::write_placement_lease_fixture(
        &expiry,
        "leased",
        &runner.config().host,
        runner.instance(),
        "/engine",
        1,
    )
    .unwrap();
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = "leased".into();
    attempt.host.clone_from(&runner.config().host);
    attempt.cleaned = true;
    let mut snapshot = serde_json::to_value(attempt).unwrap();
    snapshot["log"] = serde_json::json!([
        {"sequence":1,"newline":true,"timestamp":"1970-01-01T00:00:00.001Z","stream":"Stdout","service":"job","text":"retained"}
    ]);
    crate::pool_service::cache(
        root.path(),
        &serde_json::from_value(snapshot.clone()).unwrap(),
        false,
    )
    .unwrap();
    let call = |verb, settled_history| {
        placement_wire_call(
            root.path(),
            &runner,
            verb,
            serde_json::json!({"settled_history": settled_history}),
        )
    };
    assert!(call("runner-recover", false)["attempt"].is_null());
    assert_eq!(call("runner-logs", true)["logs"][0]["text"], "retained");
    let reply = call("runner-recover", true);
    assert_eq!(reply["attempt"]["log"][0]["text"], "retained");
    assert!(reply["placement_deadline"].is_null());
    assert!(call("runner-poll", true)["error"]
        .as_str()
        .unwrap()
        .contains("settled history requires"));
    snapshot["cleaned"] = false.into();
    crate::pool_service::cache(
        root.path(),
        &serde_json::from_value(snapshot).unwrap(),
        false,
    )
    .unwrap();
    assert!(call("runner-recover", true)["attempt"].is_null());
}

#[test]
fn placement_cleanup_proves_absence_without_an_expired_report() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    let call = |deadline| {
        placement_wire_call(
            dir.path(),
            &runner,
            "runner-recover",
            serde_json::json!({
                "expected_host": runner.config().host,
                "placement_cleanup": {"instance": runner.instance(), "deadline": wire_time(deadline)}
            }),
        )
    };
    assert!(call(crate::service::now() + 60_000)["error"].is_string());
    assert_eq!(call(1)["placement_cleaned"], true, "unused expired grant");
    let expiry = dir.path().join("placement-expiry");
    fs::create_dir(&expiry).unwrap();
    let store = fake
        .docker(&["info", "--format", "{{.DockerRootDir}}"])
        .stdout;
    let grant = |engine| {
        wrq_runner::Runner::write_placement_lease_fixture(
            &expiry,
            "leased",
            &runner.config().host,
            runner.instance(),
            engine,
            1,
        )
        .unwrap();
    };
    grant("/wrong/store");
    assert!(call(1)["error"].is_string());
    grant(std::str::from_utf8(&store).unwrap().trim());
    let reply = call(1);
    assert_eq!(reply["placement_cleaned"], true, "{reply}");
    assert!(reply["attempt"].is_null() && reply["placement_deadline"].is_null());
}

#[test]
fn placement_lease_ready_enforcer_accepts_start_and_renewal() {
    placement_start_and_renewal(false, false);
}

// r[verify cluster.placement-successor-runner]
#[test]
fn placement_lease_ready_enforcer_accepts_fenced_successor() {
    placement_start_and_renewal(true, false);
}

#[test]
fn start_confirmation_deadline_closes_prepared_placement_before_launch() {
    placement_start_and_renewal(false, true);
}
