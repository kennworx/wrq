use crate::{runner_service::AttemptLocks, runner_transport::RunnerRequest, ArchiveLimits};
use std::{
    fs,
    io::Cursor,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

pub(crate) fn placement_wire_call(
    root: &std::path::Path,
    runner: &wrq_runner::Runner,
    verb: &str,
    extra: serde_json::Value,
) -> serde_json::Value {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let (mut client, server) = UnixStream::pair().unwrap();
    let mut request = serde_json::to_value(RunnerRequest::new(verb, "leased")).unwrap();
    request
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            crate::runner_service::respond(
                root,
                runner,
                &AttemptLocks::default(),
                &RwLock::new(()),
                server,
                ArchiveLimits::default(),
            )
        });
        client
            .write_all(format!("{verb}\n{request}\n").as_bytes())
            .unwrap();
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    })
}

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
            "placement_prepare_until_ms": crate::service::now() + 60_000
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
    fs::write(
        expiry.join("leased.json"),
        serde_json::json!({
            "host": runner.config().host, "instance": runner.instance(), "deadline_ms": 1
        })
        .to_string(),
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
    fs::write(expiry.join("leased.json"), serde_json::json!({
        "host": runner.config().host, "instance": "another-instance", "deadline_ms": crate::service::now() + 60_000
    }).to_string()).unwrap();
    let reply = placement_wire_call(root.path(), &runner, "runner-poll", serde_json::json!({}));
    assert!(
        reply["error"]
            .as_str()
            .unwrap()
            .contains("placement lease owner mismatch"),
        "{reply}"
    );
    // An unreadable lease must not be mistaken for a legacy attempt without a lease.
    fs::write(expiry.join("leased.json"), "not JSON").unwrap();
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
    fs::write(
        expiry.join("leased.json"),
        serde_json::json!({
            "host": runner.config().host, "instance": runner.instance(), "deadline_ms": 1
        })
        .to_string(),
    )
    .unwrap();
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = "leased".into();
    attempt.host.clone_from(&runner.config().host);
    attempt.cleaned = true;
    let mut snapshot = serde_json::to_value(attempt).unwrap();
    snapshot["log"] = serde_json::json!([
        {"sequence":1,"newline":true,"timestamp_ms":1,"stream":"Stdout","service":"job","text":"retained"}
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
    assert!(reply["placement_deadline_ms"].is_null());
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
                "placement_cleanup": {"instance": runner.instance(), "deadline_ms": deadline}
            }),
        )
    };
    assert!(call(crate::service::now() + 60_000)["error"].is_string());
    assert_eq!(call(1)["placement_cleaned"], true, "unused expired grant");
    let expiry = dir.path().join("placement-expiry");
    fs::create_dir(&expiry).unwrap();
    let record = expiry.join("leased.json");
    let store = fake
        .docker(&["info", "--format", "{{.DockerRootDir}}"])
        .stdout;
    let mut lease = serde_json::json!({"host": runner.config().host, "instance": runner.instance(),
        "deadline_ms": 1, "engine": "wrong store"});
    fs::write(&record, lease.to_string()).unwrap();
    assert!(call(1)["error"].is_string());
    lease["engine"] = std::str::from_utf8(&store).unwrap().trim().into();
    fs::write(&record, lease.to_string()).unwrap();
    let reply = call(1);
    assert_eq!(reply["placement_cleaned"], true, "{reply}");
    assert!(reply["attempt"].is_null() && reply["placement_deadline_ms"].is_null());
}

#[test]
fn placement_lease_ready_enforcer_accepts_start_and_renewal() {
    placement_start_and_renewal(false, false);
}

#[test]
fn placement_lease_ready_enforcer_accepts_fenced_successor() {
    placement_start_and_renewal(true, false);
}

#[test]
fn start_confirmation_deadline_closes_prepared_placement_before_launch() {
    placement_start_and_renewal(false, true);
}

fn placement_start_and_renewal(successor: bool, close_before_launch: bool) {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (mut job, _) = submitted(&root);
    if successor {
        job.attempt_number = 1;
        job.rerun_on_loss = true;
        job.placement_successor = true;
    }
    let runner = wrq_runner::Runner::open(root.join("attempts"), Default::default()).unwrap();
    let expiry = root.join("placement-expiry");
    fs::create_dir(&expiry).unwrap();
    let advert = |runner: &wrq_runner::Runner| {
        placement_wire_call(&root, runner, "runner-info", serde_json::json!({}))
    };
    let wrong = fs::File::create(expiry.join("settlement-ready")).unwrap();
    std::io::Write::write_all(&mut &wrong, b"different engine").unwrap();
    wrong.try_lock().unwrap();
    assert!(advert(&runner).get("placement_lease").is_none());
    drop(wrong);
    let stop = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&stop);
    let enforcer_dir = expiry.clone();
    let enforcer =
        std::thread::spawn(move || wrq_runner::run_placement_expiry(&enforcer_dir, false, &signal));
    let start = Instant::now();
    while !runner.placement_lease_ready() {
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "enforcer never became ready"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    assert_eq!(advert(&runner)["placement_lease"], true);
    assert_eq!(advert(&runner)["placement_prepare_launch"], true);
    assert_eq!(advert(&runner)["placement_successors"], true);
    let id = job.attempt_id();
    let first = crate::service::now() + 30_000;
    let admission =
        serde_json::json!({"id": job.id, "cpus": [0], "borrowed": [], "memory_mib": 128});
    let host = runner.config().host.clone();
    let instance = runner.instance().to_owned();
    let request = |deadline| {
        serde_json::json!({"id": id, "expected_host": host,
        "placement_grant": {"instance": instance, "deadline_ms": deadline}})
    };
    let renew = |runner: &wrq_runner::Runner, deadline| {
        placement_wire_call(&root, runner, "runner-placement-renew", request(deadline))
    };
    assert!(
        renew(&runner, first)["error"].is_string(),
        "renewal cannot start an attempt"
    );
    let unprepared = placement_wire_call(&root, &runner, "runner-placement-launch", request(first));
    assert!(
        unprepared["error"]
            .as_str()
            .unwrap()
            .contains("not prepared"),
        "{unprepared}"
    );
    let mut offer = request(first);
    offer["job"] = serde_json::to_value(job).unwrap();
    offer["admission"] = admission;
    offer["archive"] = sleeping_archive().into();
    let legacy = placement_wire_call(&root, &runner, "runner-start", offer.clone());
    assert!(legacy["attempt"].is_null(), "{legacy}");
    let combined = placement_wire_call(
        &root,
        &runner,
        crate::runner_transport::LEASED_START,
        offer.clone(),
    );
    assert!(combined["error"]
        .as_str()
        .unwrap()
        .contains("requires placement preparation"));
    offer.as_object_mut().unwrap().remove("placement_grant");
    offer["placement_prepare_instance"] = runner.instance().into();
    offer["placement_prepare_until_ms"] = (first + 60_000).into();
    let mut freeze_offer = offer.clone();
    freeze_offer["job"]["job_file"] = format!(
        "{}\nfreeze=true\n",
        offer["job"]["job_file"].as_str().unwrap()
    )
    .into();
    let prepare = crate::runner_transport::PLACEMENT_PREPARE;
    let refused = placement_wire_call(&root, &runner, prepare, freeze_offer);
    assert!(
        refused["error"].as_str().unwrap().contains("freeze-ready"),
        "{refused}"
    );
    if !successor {
        offer["start_confirm_budget_secs"] = 60.into();
        offer["start_confirmation_instance"] = runner.instance().into();
    }
    let prepared = placement_wire_call(&root, &runner, prepare, offer.clone());
    assert_eq!(prepared["placement_prepared"], true, "{prepared}");
    assert!(prepared["placement_deadline_ms"].is_null(), "{prepared}");
    assert!(!fake.calls().iter().any(|call| call.contains(" start job")));
    if close_before_launch {
        let mut close = RunnerRequest::new(crate::runner_transport::CLOSE_START, &id);
        close.expected_host = Some(host.clone());
        close.start_confirmation_instance = Some(instance.clone());
        assert_close_state(&root, &runner, &close, "finished_and_cleaned_up");
        let refused =
            placement_wire_call(&root, &runner, "runner-placement-launch", request(first));
        assert!(refused["error"]
            .as_str()
            .unwrap()
            .contains("fenced against start"));
        assert!(!fake.calls().iter().any(|call| call.contains(" start job")));
        stop.store(true, Ordering::Relaxed);
        enforcer.join().unwrap().unwrap();
        return;
    }
    let runner = if successor {
        drop(runner);
        wrq_runner::Runner::open(root.join("attempts"), wrq_runner::RunnerConfig::default())
            .unwrap()
    } else {
        runner
    };
    let recovered = placement_wire_call(&root, &runner, prepare, offer);
    assert_eq!(recovered["placement_prepared"], true, "{recovered}");
    let launch = "runner-placement-launch";
    let mut invalid = request(first);
    invalid["start_confirm_deadline_ms"] = 1.into();
    let refused = placement_wire_call(&root, &runner, launch, invalid);
    assert!(refused["error"]
        .as_str()
        .unwrap()
        .contains("placement prepare"));
    let reply = placement_wire_call(&root, &runner, launch, request(first));
    assert_eq!(reply["placement_deadline_ms"], first, "{reply}");
    assert_eq!(reply["attempt"]["phase"], "Running", "{reply}");
    assert!(fake
        .calls()
        .iter()
        .any(|call| call.contains(" create --no-build --pull never")));
    let replay = placement_wire_call(&root, &runner, launch, request(first));
    assert_eq!(replay["attempt"]["phase"], "Running", "{replay}");
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| call.contains(" start job"))
            .count(),
        1
    );
    let newer = first + 15_000;
    assert_eq!(renew(&runner, newer)["placement_deadline_ms"], newer);
    assert_eq!(renew(&runner, first)["placement_deadline_ms"], newer);
    assert!(renew(&runner, first + 600_000)["error"]
        .as_str()
        .unwrap()
        .contains("timeout"));
    assert!(runner
        .install_placement_grant("absent", runner.instance(), newer, true)
        .is_err());
    assert!(runner
        .install_placement_grant(&id, "other", newer, true)
        .is_err());
    assert!(runner
        .install_placement_grant(&id, runner.instance(), 1, true)
        .is_err());
    drop(runner);
    let restarted = wrq_runner::Runner::open(root.join("attempts"), Default::default()).unwrap();
    if !successor {
        let stale = placement_wire_call(&root, &restarted, launch, request(newer));
        assert!(
            stale["error"]
                .as_str()
                .is_some_and(|error| error.contains("receipt lost on restart")),
            "{stale}"
        );
        assert!(
            stale["attempt"].is_null() && stale["safe_to_release"] == false,
            "{stale}"
        );
    }
    let poll = placement_wire_call(
        &root,
        &restarted,
        "runner-poll",
        serde_json::json!({"id": id}),
    );
    assert_eq!(poll["placement_deadline_ms"], newer, "{poll}");
    stop.store(true, Ordering::Relaxed);
    enforcer.join().unwrap().unwrap();
    assert!(advert(&restarted).get("placement_lease").is_none());
    assert!(restarted
        .install_placement_grant(&id, restarted.instance(), newer, true)
        .is_err());
    let attempt = restarted.cancel(&id).unwrap();
    assert!(attempt.cleaned);
    wrq_runner::run_placement_expiry(&expiry, true, &AtomicBool::new(false)).unwrap();
    let calls = fake.calls();
    wrq_runner::run_placement_expiry(&expiry, true, &AtomicBool::new(false)).unwrap();
    assert_eq!(fake.calls(), calls, "cleaned settlement rescanned Docker");
    // No settled-history request: the coordinator has not accepted the terminal snapshot.
    let page = placement_wire_call(
        &root,
        &restarted,
        "runner-logs",
        serde_json::json!({"id": id}),
    );
    assert!(page["error"].is_null(), "{page}");
    assert!(
        page["attempt"].is_null() && page["placement_stop_ms"].is_null(),
        "{page}"
    );
    let settled = placement_wire_call(
        &root,
        &restarted,
        "runner-poll",
        serde_json::json!({"id": id}),
    );
    assert_eq!(settled["attempt"]["outcome"], "Cancelled", "{settled}");
    assert!(settled["placement_stop_ms"].as_u64().is_some(), "{settled}");
}

#[test]
fn placement_review_refuses_a_nonzero_attempt_before_create() {
    refused_placement_offer(1, sleeping_archive(), "first attempt");
}

#[test]
fn placement_review_refuses_build_in_resolved_dependency_before_create() {
    let archive = compose_archive(b"services:\n  job:\n    image: alpine:3.20\n    depends_on: [side]\n  side:\n    image: alpine:3.20\n    build: .\n");
    refused_placement_offer(0, archive, "Compose builds");
}

#[test]
fn placement_review_refuses_registry_pulls_inside_create() {
    let refresh =
        compose_archive(b"services:\n  job:\n    image: alpine:3.20\n    pull_policy: always\n");
    refused_placement_offer(0, refresh, "does not support image refresh");
    let mount = compose_archive(b"services:\n  job:\n    image: alpine:3.20\n    volumes: [{type: image, source: missing.invalid/mount:1, target: /mount}]\n");
    refused_placement_offer(0, mount, "does not support image-backed mounts");
    let model = compose_archive(b"models: {example: {model: other:1}}\nservices: {job: {image: alpine:3.20, models: [example]}}\n");
    refused_placement_offer(0, model, "does not support Compose models or providers");
}

fn refused_placement_offer(number: u64, archive: String, expected: &str) {
    use std::io::Write as _;
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (mut job, _) = submitted(&root);
    job.attempt_number = number;
    let runner = wrq_runner::Runner::open(root.join("attempts"), Default::default()).unwrap();
    let expiry = root.join("placement-expiry");
    fs::create_dir(&expiry).unwrap();
    let ready = fs::File::create(expiry.join("settlement-ready")).unwrap();
    let engine = fake.docker(&["info", "--format", "{{.DockerRootDir}}"]);
    assert_eq!(engine.code, 0);
    (&ready).write_all(engine.text().trim().as_bytes()).unwrap();
    ready.try_lock().unwrap();
    let reply = placement_wire_call(
        &root,
        &runner,
        crate::runner_transport::PLACEMENT_PREPARE,
        serde_json::json!({
            "id": job.attempt_id(), "expected_host": runner.config().host, "job": job, "archive": archive,
            "admission": {"id": job.id, "cpus": [0], "borrowed": [], "memory_mib": 128},
            "placement_prepare_instance": runner.instance(),
            "placement_prepare_until_ms": crate::service::now() + 30_000
        }),
    );
    if runner.attempt(&job.id).is_ok() {
        runner.cancel(&job.id).unwrap();
    }
    assert!(
        !fake
            .calls()
            .iter()
            .any(|call| call.contains(" create --build") || call.contains(" create --no-build")),
        "a refused placement reached Compose create: {reply}"
    );
    assert!(reply.to_string().contains(expected), "{reply}");
}

#[test]
fn poll_fault_logging_is_rate_limited_per_path_and_resets() {
    let mut faults = crate::runner_service::PollFaults::default();
    let now = Instant::now();
    let a = std::path::Path::new("/a");
    let b = std::path::Path::new("/b");
    assert!(faults.observe(a, true, now));
    assert!(!faults.observe(a, true, now + Duration::from_secs(1)));
    assert!(!faults.observe(a, true, now + Duration::from_secs(59)));
    assert!(faults.observe(b, true, now + Duration::from_secs(59)));
    assert!(faults.observe(a, true, now + Duration::from_secs(60)));
    assert!(!faults.observe(a, false, now + Duration::from_secs(61)));
    assert!(faults.observe(a, true, now + Duration::from_secs(62)));
}

#[test]
fn standalone_poll_records_corrupt_state_fault() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Arc::new(
        wrq_runner::Runner::open(root.path().join("attempts"), Default::default()).unwrap(),
    );
    let path = runner.directory("broken");
    fs::create_dir(&path).unwrap();
    let _ = wrq_runner::SqliteAttemptDb::open(&root.path().join("attempts")).unwrap();
    let conn = rusqlite::Connection::open(root.path().join("attempts/attempts.sqlite")).unwrap();
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, record) VALUES ('broken', 'Running', 0, 0, 0, 1, 'invalid json')",
        [],
    )
    .unwrap();
    let locks = Arc::new(AttemptLocks::default());
    let maintenance = Arc::new(std::sync::RwLock::new(()));
    let faults = Arc::new(std::sync::Mutex::new(
        crate::runner_service::PollFaults::default(),
    ));
    let mut polls = std::collections::BTreeMap::new();
    crate::runner_service::poll_attempts(
        root.path(),
        &runner,
        &locks,
        &maintenance,
        &mut polls,
        &faults,
    )
    .unwrap();
    for (_, task) in polls {
        task.join().unwrap();
    }
    assert!(!faults.lock().unwrap().observe(&path, true, Instant::now()));
}

#[test]
fn recover_reply_names_quarantined_failure_and_falls_back() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        wrq_runner::Runner::open(root.path().join("attempts"), Default::default()).unwrap();
    let quarantine = runner.directory("broken.unreadable");
    fs::create_dir(&quarantine).unwrap();
    let path = runner
        .directory("broken")
        .parent()
        .unwrap()
        .join("attempts.sqlite");
    let sidecar = quarantine.join("unreadable-error.json");
    fs::write(
        &sidecar,
        serde_json::to_vec(&serde_json::json!({"path":path,"error":"bad state","observed_at":1}))
            .unwrap(),
    )
    .unwrap();
    let call = || {
        let (mut client, server) = UnixStream::pair().unwrap();
        writeln!(client, "runner-recover").unwrap();
        writeln!(
            client,
            "{}",
            serde_json::to_string(&RunnerRequest::new("runner-recover", "broken")).unwrap()
        )
        .unwrap();
        crate::runner_service::respond(
            root.path(),
            &runner,
            &AttemptLocks::default(),
            &RwLock::new(()),
            server,
            ArchiveLimits::default(),
        );
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes).unwrap();
        serde_json::from_slice::<crate::runner_transport::RunnerReply>(&bytes).unwrap()
    };
    let reply = call();
    assert!(reply.safe_to_release);
    let error = reply.error.unwrap();
    assert!(
        error.contains(&path.display().to_string()) && error.contains("bad state"),
        "{error}"
    );
    let latest = runner.directory("broken.unreadable.1");
    fs::create_dir(&latest).unwrap();
    let latest_sidecar = latest.join("unreadable-error.json");
    let missing = call();
    assert!(missing.safe_to_release && !missing.error.unwrap().contains("bad state"));
    fs::write(&latest_sidecar, "bad json").unwrap();
    let reply = call();
    assert!(reply.safe_to_release && !reply.error.unwrap().contains("bad state"));
}

#[test]
fn standalone_runner_answers_while_configured_image_recording_is_blocked() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    fake.image("wrq-job:current", &root);
    let hook_root = root.clone();
    let delayed = Arc::new(AtomicBool::new(false));
    fake.on_call(move |_, op| {
        if op == "list_images" && !delayed.swap(true, Ordering::SeqCst) {
            let _ = fs::write(hook_root.join("inventory"), "");
            for _ in 0..200 {
                if hook_root.join("release").exists() {
                    break;
                }
                wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
            }
            return Some(Err(std::io::Error::other("simulated inspect failure")));
        }
        None
    });
    let stop = Arc::new(AtomicBool::new(false));
    let service_stop = Arc::clone(&stop);
    let service_root = root.clone();
    let task = std::thread::spawn(move || {
        crate::runner_service::serve_inner(
            &service_root,
            wrq_runner::RunnerConfig {
                image_names: vec!["wrq-job:current".into()],
                ..Default::default()
            },
            ArchiveLimits::default(),
            &service_stop,
            Duration::from_secs(60),
        )
        .unwrap();
    });
    wait_for("recording to reach Docker", || {
        root.join("inventory")
            .exists()
            .then_some(())
            .ok_or_else(|| "no Docker call".into())
    });
    let mut reply = Vec::new();
    let verb = crate::runner_transport::CPU_LOAD;
    let result = crate::proxy(
        &root,
        verb,
        Cursor::new(serde_json::to_vec(&RunnerRequest::new(verb, "")).unwrap()),
        &mut reply,
    );
    fs::write(root.join("release"), "").unwrap();
    wait_for("the recording to finish", || {
        crate::Startup::read(&root)
            .and_then(|report| report.image_recording)
            .filter(|status| status.contains("failed after"))
            .ok_or_else(|| "recording is still running".into())
    });
    stop.store(true, Ordering::Relaxed);
    task.join().unwrap();
    assert_eq!(fake.docker(&["image", "rm", "wrq-job:current"]).code, 0);
    result.unwrap();
    assert!(
        serde_json::from_slice::<crate::runner_transport::RunnerReply>(&reply)
            .unwrap()
            .error
            .is_none()
    );
}

#[test]
fn exit_wake_drain_is_bounded_and_handles_empty_queue() {
    let (send, receive) = std::sync::mpsc::channel();
    crate::runner_service::wait_for_exit_wake(&receive);
    send.send(()).unwrap();
    crate::runner_service::wait_for_exit_wake(&receive);
    assert!(receive.try_recv().is_err());
    for _ in 0..33 {
        send.send(()).unwrap();
    }
    crate::runner_service::wait_for_exit_wake(&receive);
    receive.try_recv().unwrap();
    assert!(receive.try_recv().is_err());
}

#[test]
fn docker_runner_image_plan_is_read_only_over_the_socket() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image("wrq-job:current", root.path());
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let locks = AttemptLocks::default();
    let maintenance = RwLock::new(());
    let (mut client, server) = UnixStream::pair().unwrap();
    let request = RunnerRequest::new("runner-images-plan", "images");
    writeln!(client, "runner-images-plan").unwrap();
    writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
    crate::runner_service::respond(
        root.path(),
        &runner,
        &locks,
        &maintenance,
        server,
        ArchiveLimits::default(),
    );
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).unwrap();
    let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
    assert!(reply
        .error
        .unwrap()
        .contains("image retention metadata is not recorded yet"));
    assert!(reply.image_plan.is_none());
    let (mut client, server) = UnixStream::pair().unwrap();
    let mut request = RunnerRequest::new("runner-images-base-plan", "images");
    request.expected_host = Some("local".into());
    writeln!(
        client,
        "{}\n{}",
        request.verb,
        serde_json::to_string(&request).unwrap()
    )
    .unwrap();
    crate::runner_service::respond(
        root.path(),
        &runner,
        &locks,
        &maintenance,
        server,
        ArchiveLimits::default(),
    );
    let reply: crate::runner_transport::RunnerReply = serde_json::from_reader(client).unwrap();
    assert_eq!(reply.image_plan.unwrap().would_remove, 0);
    assert_eq!(fake.docker(&["image", "rm", "wrq-job:current"]).code, 0);
}

#[test]
fn pool_fence_release_before_reserve_closes_the_epoch() {
    use std::{io::Write, os::unix::net::UnixStream, sync::RwLock};
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", root.path());
    let runner = wrq_runner::Runner::new(root.path().join("attempts"), Default::default()).unwrap();
    let locks = AttemptLocks::default();
    let maintenance = RwLock::new(());
    let call = |request: &RunnerRequest| {
        let verb = &request.verb;
        let (mut client, server) = UnixStream::pair().unwrap();
        writeln!(
            client,
            "{verb}\n{}",
            serde_json::to_string(&request).unwrap()
        )
        .unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                crate::runner_service::respond(
                    root.path(),
                    &runner,
                    &locks,
                    &maintenance,
                    server,
                    ArchiveLimits::default(),
                )
            });
            serde_json::from_reader::<_, crate::runner_transport::RunnerReply>(client).unwrap()
        })
    };
    let request = |verb: &str, id: &str| {
        let mut request = RunnerRequest::new(verb, id);
        request.image_reservation = Some("epoch".into());
        request.expected_host = Some("local".into());
        request
    };
    let send = |verb| call(&request(verb, "late"));
    let known = crate::runner_image_fence::RELEASE_KNOWN;
    let reserve = crate::runner_image_fence::RESERVE_BOUND;
    let bind = crate::runner_image_fence::BIND;
    let mut bound = request(known, "bound");
    bound.image_reservation = Some("bound-epoch".into());
    assert!(call(&bound)
        .error
        .unwrap()
        .contains("not found on this engine"));
    bound.verb = reserve.into();
    assert!(call(&bound)
        .error
        .unwrap()
        .contains("not found on this engine"));
    bound.verb = bind.into();
    assert!(call(&bound).error.is_none());
    bound.verb = reserve.into();
    assert!(call(&bound).error.is_none());
    bound.verb = known.into();
    let lock = crate::runner_service::attempt_lock(&locks, "bound").unwrap();
    std::thread::scope(|scope| {
        let guard = lock.lock().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let bound = &bound;
        scope.spawn(move || {
            let _sent = send.send((0..33).map(|_| call(bound)).collect::<Vec<_>>());
        });
        let results = receive.recv_timeout(std::time::Duration::from_secs(2));
        assert!(call(&RunnerRequest::new("runner-info", "")).error.is_none());
        drop(guard);
        for reply in results.expect("release retries queued behind attempt work") {
            assert!(!reply.safe_to_release);
            assert!(reply.error.unwrap().contains("busy"));
        }
    });
    let mut still_live = request(reserve, "bound");
    still_live
        .image_reservation
        .clone_from(&bound.image_reservation);
    assert!(
        call(&still_live).error.is_none(),
        "contention did not close the epoch"
    );
    assert!(
        call(&bound).not_accepted,
        "closed epoch proves no start was accepted"
    );
    assert!(call(&bound).not_accepted, "release proof can be replayed");
    bound.verb = reserve.into();
    assert!(call(&bound).error.unwrap().contains("closed"));
    let coordinator = root.path().join("coordinator");
    fs::create_dir(&coordinator).unwrap();
    let (job, _) = submitted(&coordinator);
    let mut create = request("runner-start", "job-2");
    create.bind_image_reservation(Some("create".into()));
    let mut create_job = job.clone();
    create_job.id = "job-2".into();
    create.job = Some(create_job);
    create.archive = Some(compose_archive(
        b"services:\n  job:\n    image: no-pull.invalid/job:missing\n    build: .\n",
    ));
    create.admission = Some(wrq_core::Admission {
        id: wrq_core::JobId::new("job-2"),
        cpus: vec![0],
        borrowed: vec![],
        memory_mib: 128,
        tests_pool: None,
        cpu_rounded_from: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
    });
    let mut reserve = request("runner-images-reserve", "job-2");
    reserve.image_reservation = Some("create".into());
    assert!(call(&reserve).error.is_none());
    let mut blocked = RunnerRequest::new("runner-fenced-start", "blocked");
    blocked.expected_host = create.expected_host.clone();
    blocked.image_reservation = Some("blocked-epoch".into());
    let mut blocked_job = job.clone();
    blocked_job.id = "blocked".into();
    blocked.job = Some(blocked_job);
    blocked.archive.clone_from(&create.archive);
    blocked.admission.clone_from(&create.admission);
    blocked.admission.as_mut().unwrap().id = wrq_core::JobId::new("blocked");
    let mut control = request("runner-images-reserve", "blocked");
    control
        .image_reservation
        .clone_from(&blocked.image_reservation);
    assert!(call(&control).error.is_none());
    let override_path = runner.directory("blocked").join("override.yml");
    fs::create_dir_all(&override_path).unwrap();
    let before = fake.calls();
    let error = call(&blocked).error.unwrap();
    assert!(
        error.contains("File exists") || error.contains("directory"),
        "{error}"
    );
    assert!(!fake
        .calls()
        .iter()
        .skip(before.len())
        .any(|call| call.contains(" create --no-build")));
    fs::remove_dir(&override_path).unwrap();
    control.verb = "runner-images-release".into();
    let release = call(&control);
    assert!(release.error.is_none(), "{:?}", release.error);
    assert!(call(&blocked).error.unwrap().contains("reservation"));
    assert_eq!(fake.docker(&["volume", "rm", "wrq-blocked"]).code, 0);

    let reply = call(&create);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    assert_eq!(reply.attempt.unwrap().phase, wrq_runner::Phase::Ended);
    let calls = fake.calls();
    assert!(
        calls.iter().any(|call| call.contains("create --no-build")),
        "{calls:?}"
    );
    assert!(!calls.iter().any(|call| call.contains("create --build")));
    assert!(call(&request("runner-images-reserve", "job-1"))
        .error
        .is_none());
    let mut invalid = request("runner-start", "job-1");
    invalid.bind_image_reservation(Some("epoch".into()));
    invalid.job = Some(job);
    assert!(call(&invalid).error.unwrap().contains("requires archive"));
    assert!(call(&request("runner-images-release", "job-1"))
        .error
        .is_none());
    let before = fake.calls();
    for verb in ["runner-start", "runner-image-check"] {
        let mut legacy = RunnerRequest::new(verb, "late");
        legacy.expected_host = Some("local".into());
        legacy.job.clone_from(&invalid.job);
        assert_eq!(
            call(&legacy).error.as_deref(),
            Some("missing image reservation")
        );
    }
    let mut released = request("runner-images-release", "late");
    released.image_reservation = Some("late-epoch".into());
    assert!(call(&released).error.is_none());
    fs::write(root.path().join("batch-images"), r#"{"state":"ambiguous","versions":["localhost/tool:old"],"epoch":1,"owner":"test","at_ms":0}"#).unwrap();
    assert!(send("runner-images-reserve").error.is_some());
    for verb in ["runner-start", "runner-image-check"] {
        let mut delayed = request(verb, "late");
        delayed.bind_image_reservation(Some("late-epoch".into()));
        assert!(call(&delayed).error.unwrap().contains("reservation"));
        let legacy = crate::runner_service::operation_other(
            root.path(),
            &runner,
            &delayed,
            ArchiveLimits::default(),
            &locks,
        );
        assert!(legacy
            .unwrap_err()
            .to_string()
            .contains("unknown runner verb"));
    }
    assert_eq!(fake.calls(), before);
    let engine = root.path().join("clearance-engine");
    fs::create_dir(&engine).unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", &engine);
    let clearance = |verb| {
        let mut req = request(verb, "abandoned");
        req.image_reservation = Some("abandoned-epoch".into());
        call(&req)
    };
    assert!(clearance("runner-images-reserve").error.is_none());
    let path = engine.join("pool-abandoned-epoch");
    let mut saved: serde_json::Value = crate::image_fence::read(&path).unwrap().unwrap();
    saved["build_pending"] = true.into(); // No retained build handles after restart.
    crate::image_fence::record(&path, &saved).unwrap();
    assert!(clearance(known)
        .error
        .unwrap()
        .contains("unconfirmed builds"));
    let op = |verb, id| {
        let mut request = RunnerRequest::new(verb, id);
        request.expected_host = Some("local".into());
        request
    };
    let select = op(crate::base_prune::SELECT, "prune");
    assert!(call(&select)
        .error
        .unwrap()
        .contains("pool-abandoned-epoch"));
    let clear = op(crate::base_prune::CLEAR_INTAKE, "pool-abandoned-epoch");
    {
        let _busy = maintenance.read().unwrap();
        assert!(call(&clear).error.unwrap().contains("in flight"));
    }
    let compose = crate::base_prune_tests::running_service(
        &fake,
        &engine,
        "one-job",
        "image: alpine:3.20\n    labels: {wrq.job: ci-1}",
    );
    assert!(call(&clear).error.unwrap().contains("running job ci-1"));
    compose("down");
    assert!(call(&clear).error.is_none());
    let saved: serde_json::Value = crate::image_fence::read(&path).unwrap().unwrap();
    assert!(saved["cleared_at_ms"].is_u64());
    assert!(call(&clear).error.unwrap().contains("already"));
    assert!(clearance(known).error.is_none());
    assert!(clearance(crate::runner_image_fence::RESERVE_BOUND)
        .error
        .unwrap()
        .contains("closed"));
    assert!(call(&select).error.is_none());
}

#[test]
fn pool_fence_holds_accepted_work_until_runner_cleanup() {
    use crate::runner_image_fence::with_reservation;
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", root.path());
    let runner = wrq_runner::Runner::new(root.path().join("attempts"), Default::default()).unwrap();
    let locks = AttemptLocks::default();
    let call = |verb: &str| {
        let mut request = RunnerRequest::new(verb, "job-1");
        request.image_reservation = Some("epoch".into());
        with_reservation(&runner, &locks, &request, |_, mark| {
            if verb == "runner-fenced-start" {
                mark()?;
            }
            Ok(Default::default())
        })
    };
    call("runner-images-reserve").unwrap();
    call("runner-fenced-start").unwrap();
    assert!(call("runner-images-release").is_err());
    assert!(call("runner-fenced-start").is_err());
    let path = runner.directory("job-1");
    fs::create_dir_all(&path).unwrap();
    let mut attempt = crate::pool_service_tests::ended_attempt();
    for (phase, cleaned, releases) in [
        (wrq_runner::Phase::Running, false, false),
        (wrq_runner::Phase::Ended, false, false),
        (wrq_runner::Phase::Ended, true, true),
    ] {
        attempt.phase = phase;
        attempt.cleaned = cleaned;
        wrq_runner::save_attempt_to_db(path.parent().unwrap(), &attempt).unwrap();
        assert_eq!(call("runner-images-release").is_ok(), releases);
    }
    assert!(call("runner-images-reserve").is_err());
    assert!(fake.calls().iter().all(|call| !call.contains("compose")));
}

#[test]
fn pool_fence_keeps_build_reservation_after_runner_restart() {
    use crate::runner_image_fence::with_reservation;
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", root.path());
    let runner = wrq_runner::Runner::new(root.path().join("attempts"), Default::default()).unwrap();
    let before = AttemptLocks::default();
    let after = AttemptLocks::default();
    let call = |locks: &AttemptLocks, verb: &str, token: &str| {
        let mut request = RunnerRequest::new(verb, "job-1");
        request.image_reservation = Some(token.into());
        with_reservation(&runner, locks, &request, |_, _| Ok(Default::default()))
    };
    call(&before, "runner-images-reserve", "unconfirmed").unwrap();
    call(&before, "runner-fenced-image-check", "unconfirmed").unwrap();
    assert!(call(&after, "runner-images-release", "unconfirmed")
        .unwrap_err()
        .to_string()
        .contains("unconfirmed builds"));
    assert!(call(&after, "runner-fenced-image-check", "unconfirmed").is_err());
    call(&before, "runner-images-reserve", "partial").unwrap();
    let mut partial = RunnerRequest::new("runner-fenced-image-check", "job-1");
    partial.image_reservation = Some("partial".into());
    let error = with_reservation(&runner, &before, &partial, |_, _| {
        anyhow::bail!("invalid archive before preparing images");
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "invalid archive before preparing images");
    call(&before, "runner-images-release", "partial").unwrap();

    call(&before, "runner-images-reserve", "never-built").unwrap();
    call(&before, "runner-fenced-image-check", "never-built").unwrap();
    call(&before, "runner-fenced-image-check", "never-built").unwrap();
    call(&before, "runner-images-release", "never-built").unwrap();
    call(&after, "runner-images-release", "never-built").unwrap();
}

#[test]
fn inventory_operation_reads_the_runner_engine() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image("wrq-inventory:latest", root.path());
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let (mut client, server) = UnixStream::pair().unwrap();
    let request = RunnerRequest::new("runner-images-inventory", "");
    writeln!(client, "runner-images-inventory").unwrap();
    writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
    crate::runner_service::respond(
        root.path(),
        &runner,
        &AttemptLocks::default(),
        &RwLock::new(()),
        server,
        ArchiveLimits::default(),
    );
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).unwrap();
    let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
    let inventory = reply.image_inventory.unwrap();
    assert!(inventory.render(0, false).contains("wrq-inventory:latest"));
    assert_eq!(
        fake.docker(&["image", "rm", "wrq-inventory:latest"]).code,
        0
    );
}

#[test]
fn the_operation_takes_the_admission_lock_and_reports_removed_skipped_failed() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image("wrq-remove:latest", root.path());
    fake.image("other:latest", root.path());
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let locks = AttemptLocks::default();
    let maintenance = RwLock::new(());
    let held = maintenance.read().unwrap();
    let (mut client, server) = UnixStream::pair().unwrap();
    let mut request = RunnerRequest::new("runner-adopt-unlabelled-host", "images");
    request.expected_host = Some(runner.config().host.clone());
    request.image_ids = vec![
        "wrq-remove:latest".into(),
        "other:latest".into(),
        "missing".into(),
    ];
    request.min_age_s = 0;
    writeln!(client, "runner-adopt-unlabelled-host").unwrap();
    writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
    std::thread::scope(|scope| {
        let task = scope.spawn(|| {
            crate::runner_service::respond(
                root.path(),
                &runner,
                &locks,
                &maintenance,
                server,
                ArchiveLimits::default(),
            );
        });
        wrq_runner::clock::sleep_blocking(Duration::from_millis(30));
        assert!(!task.is_finished());
        drop(held);
        task.join().unwrap();
    });
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).unwrap();
    let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
    let report = reply.adopt_report.unwrap();
    assert_eq!(report.removed.len(), 1);
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.failed.len(), 1);
    assert_eq!(fake.docker(&["image", "rm", "other:latest"]).code, 0);
}

#[test]
fn an_older_runner_answers_unsupported() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let locks = AttemptLocks::default();
    let request = RunnerRequest::new("runner-adopt-unlabelled-host", "");
    // Replay the previous runner's validation and dispatch on the serialized request.
    let wire = serde_json::to_vec(&request).unwrap();
    let request: RunnerRequest = serde_json::from_slice(&wire).unwrap();
    crate::coordinator::valid_id(&request.id).unwrap();
    let older_error = crate::runner_service::operation_other(
        root.path(),
        &runner,
        &request,
        ArchiveLimits::default(),
        &locks,
    )
    .unwrap_err();
    let reply = crate::runner_transport::RunnerReply {
        error: Some(older_error.to_string()),
        ..Default::default()
    };
    let error = crate::runner_transport::runner_result(&request.verb, reply).unwrap_err();
    assert!(error.to_string().contains("unsupported"), "{error}");
}

#[test]
fn guarded_adoption_refuses_a_remapped_runner_before_docker() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image("wrq-target:latest", root.path());
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let request = RunnerRequest::new("runner-adopt-unlabelled-host", "images");
    let mut wire = serde_json::to_value(request).unwrap();
    wire["expected_host"] = "different-host".into();
    wire["image_ids"] = serde_json::json!(["wrq-target:latest"]);
    let (mut client, server) = UnixStream::pair().unwrap();
    writeln!(client, "runner-adopt-unlabelled-host").unwrap();
    writeln!(client, "{wire}").unwrap();
    crate::runner_service::respond(
        root.path(),
        &runner,
        &AttemptLocks::default(),
        &RwLock::new(()),
        server,
        ArchiveLimits::default(),
    );
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).unwrap();
    let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
    assert!(reply.error.unwrap().contains("host mismatch"));
    assert!(!fake.calls().iter().any(|call| call.contains("image rm")));
    assert_eq!(fake.docker(&["image", "rm", "wrq-target:latest"]).code, 0);
}

#[test]
fn adoption_rejects_a_missing_sentinel() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let mut request = RunnerRequest::new("runner-adopt-unlabelled", "");
    request.id.clear();
    let (mut client, server) = UnixStream::pair().unwrap();
    writeln!(client, "runner-adopt-unlabelled").unwrap();
    writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
    crate::runner_service::respond(
        root.path(),
        &runner,
        &AttemptLocks::default(),
        &RwLock::new(()),
        server,
        ArchiveLimits::default(),
    );
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).unwrap();
    let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
    assert!(reply.error.unwrap().contains("sentinel"));
    assert!(fake.calls().iter().all(|call| !call.contains("image rm")));
}

#[test]
fn runner_request_defaults_to_current_protocol() {
    let request = RunnerRequest::new("runner-info", "");
    assert_eq!(request.version, wrq_core::PROTOCOL_VERSION);
    assert!(request.archive.is_none());
}

#[test]
fn docker_runner_refuses_a_coordinator_owned_state_directory() {
    use fs2::FileExt;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let owner = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.path().join("coordinator.lock"))
        .unwrap();
    owner.try_lock_exclusive().unwrap();
    let result = crate::serve_runner(
        root.path(),
        wrq_runner::RunnerConfig::default(),
        ArchiveLimits::default(),
        &AtomicBool::new(true),
    );
    assert!(result.unwrap_err().to_string().contains("state directory"));
    assert!(!root.path().join("runner.sock").exists());
}

fn archive() -> String {
    compose_archive(b"services:\n  job:\n    image: alpine:3.20\n    command: ['sh', '-c', 'echo retained; exit 23']\n")
}

fn compose_archive(compose: &[u8]) -> String {
    use base64::Engine;
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_size(compose.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "compose.yml", &compose[..])
        .unwrap();
    base64::engine::general_purpose::STANDARD.encode(tar.into_inner().unwrap().finish().unwrap())
}

pub(crate) fn submitted(root: &std::path::Path) -> (crate::Job, String) {
    let mut coordinator = crate::Coordinator::open(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let mut submission = crate::coordinator_tests::submission();
    submission.archive = archive();
    submission.lease = None;
    // The job's 5 s limit counts from before `compose create`: too tight on a loaded host (as in `service_tests`).
    submission.job_file = submission
        .job_file
        .replace("timeout='5s'", "timeout='300s'");
    let mut submit = crate::Request::new("submit");
    submit.submission = Some(submission.clone());
    coordinator.handle(&submit, 0).unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.cpu_ids = vec![0];
    (job, submission.archive)
}

#[test]
fn fence_transport_does_not_wait_for_inherited_output_to_close() {
    use crate::runner_transport::{Remote, RunnerClient};
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir_in("../../tmp").unwrap();
    let shim = "#!/bin/sh\n(sleep 2) &\nprintf 'transport exited' >&2\nexit 124\n";
    for name in ["docker", "timeout"] {
        let path = bin.path().join(name);
        fs::write(&path, shim).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let prior_path = std::env::var_os("PATH").unwrap_or_default();
    std::env::set_var(
        "PATH",
        std::env::join_paths(
            std::iter::once(bin.path().to_path_buf()).chain(std::env::split_paths(&prior_path)),
        )
        .unwrap(),
    );
    let remote = Remote {
        context: "test".into(),
        container: "test".into(),
    };
    let start = std::time::Instant::now();
    let error = remote
        .call(&RunnerRequest::new("runner-images-release-known", "job"))
        .unwrap_err();
    assert!(error.to_string().contains("transport exited"), "{error}");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(1),
        "waited for inherited output"
    );
}

#[test]
fn inventory_transport_uses_a_longer_deadline() {
    use crate::runner_transport::RunnerClient;
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir_in("../../tmp").unwrap();
    let timeout = bin.path().join("timeout");
    fs::write(
        &timeout,
        "#!/bin/sh\nprintf 'deadline=%s' \"$1\" >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&timeout, fs::Permissions::from_mode(0o755)).unwrap();
    let prior_path = std::env::var_os("PATH").unwrap_or_default();
    std::env::set_var(
        "PATH",
        std::env::join_paths(
            std::iter::once(bin.path().to_path_buf()).chain(std::env::split_paths(&prior_path)),
        )
        .unwrap(),
    );
    let remote = crate::runner_transport::Remote {
        context: "test".into(),
        container: "test".into(),
    };
    for (verb, expected) in [
        ("runner-images-inventory", "deadline=600"),
        ("runner-info", "deadline=5"),
        (crate::runner_transport::CPU_LOAD, "deadline=2"),
    ] {
        let error = remote
            .call(&RunnerRequest::new(verb, "images"))
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
    let error = remote
        .call(&RunnerRequest::new(
            crate::base_prune::CLEAR_INTAKE,
            "epoch",
        ))
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("intake clearance outcome unknown"));
}

#[test]
fn exec_transport_names_the_side_with_the_older_protocol() {
    use crate::runner_transport::{Remote, RunnerClient, RunnerReply};
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir_in("../../tmp").unwrap();
    let timeout = bin.path().join("timeout");
    let prior_path = std::env::var_os("PATH").unwrap_or_default();
    std::env::set_var(
        "PATH",
        std::env::join_paths(
            std::iter::once(bin.path().to_path_buf()).chain(std::env::split_paths(&prior_path)),
        )
        .unwrap(),
    );
    let remote = Remote {
        context: "test".into(),
        container: "test".into(),
    };
    for (version, side) in [(0, "runner"), (u32::MAX, "coordinator")] {
        let reply = serde_json::to_string(&RunnerReply {
            version,
            ..RunnerReply::default()
        })
        .unwrap();
        fs::write(
            &timeout,
            format!("#!/bin/sh\ncat >/dev/null\nprintf '%s' '{reply}'\n"),
        )
        .unwrap();
        fs::set_permissions(&timeout, fs::Permissions::from_mode(0o755)).unwrap();
        let error = remote
            .call(&RunnerRequest::new("runner-info", ""))
            .unwrap_err();
        assert!(
            error.to_string().contains(&format!("update the {side}")),
            "{error}"
        );
    }
}

#[test]
fn docker_missing_runner_reports_a_host_fault() {
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let (job, _) = submitted(root.path());
    let remote = crate::runner_transport::Remote {
        context: "default".into(),
        container: format!(
            "wrq-missing-runner-{}",
            root.path().file_name().unwrap().to_string_lossy()
        ),
    };
    let error = crate::runner_transport::RunnerClient::logs_checked(&remote, &job, 0).unwrap_err();
    let fault = error
        .downcast_ref::<crate::runner_transport::RunnerFault>()
        .unwrap();
    assert!(!fault.safe_to_release);
    assert!(fault.message.contains("runner transport"));
}

#[test]
fn docker_runner_drops_the_archives_of_ended_unexpired_attempts() {
    let _docker = wrq_runner::MockEngine::install();
    let directory = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(directory.path()).unwrap();
    let (config, _created) = crate::service_tests::ended_job(&root, true);
    let runner = wrq_runner::Runner::new(root.join("attempts"), config).unwrap();
    let tree = runner.recover_attempt("job-1").unwrap().tree;
    // A runner on another host holds its own copy of the input, which it drops at the next
    // pass although the attempt's record stays within retention.
    fs::create_dir_all(&tree).unwrap();
    fs::write(tree.with_extension("tar.gz"), "input").unwrap();
    let orphan = root.join("archives/unreferenced");
    fs::create_dir(&orphan).unwrap();
    fs::write(orphan.with_extension("tar.gz"), "unreferenced input").unwrap();
    crate::input_retention_tests::age_archive(&orphan);
    crate::input_retention_tests::age_archive(&tree);
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(runner.recover_attempt("job-1").is_ok(), "the record stays");
    assert!(!tree.exists(), "an ended attempt keeps no input tree");
    assert!(!tree.with_extension("tar.gz").exists());
    assert!(!orphan.exists());
    assert!(!orphan.with_extension("tar.gz").exists());
}

#[test]
fn docker_runner_pruning_keeps_a_checkpoint_the_coordinator_references_without_an_attempt() {
    let _docker = wrq_runner::MockEngine::install();
    let directory = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(directory.path()).unwrap();
    let config = wrq_runner::RunnerConfig {
        host: format!("prune-{}", root.file_name().unwrap().to_string_lossy()),
        ..Default::default()
    };
    let runner = wrq_runner::Runner::new(root.join("attempts"), config).unwrap();
    // A reference outlives the runner's record of the attempt: the coordinator still pins it.
    let referenced = root.join("attempts/checkpoints/referenced");
    let unreferenced = root.join("attempts/checkpoints/unreferenced");
    fs::create_dir_all(&referenced).unwrap();
    fs::create_dir(&unreferenced).unwrap();
    crate::runner_service::save_checkpoint_references(
        &root,
        &std::collections::BTreeSet::from(["referenced".to_owned()]),
    )
    .unwrap();
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(referenced.is_dir(), "a referenced checkpoint must be kept");
    assert!(!unreferenced.exists());
}

#[test]
fn docker_runner_pruning_protects_active_and_expired_checkpoint_references() {
    let _docker = wrq_runner::MockEngine::install();
    let directory = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(directory.path()).unwrap();
    let config = wrq_runner::RunnerConfig {
        retention_age: Duration::ZERO,
        archive_retention_age: Duration::ZERO,
        disk_floor: 0,
        ..Default::default()
    };
    let runner = wrq_runner::Runner::new(root.join("attempts"), config.clone()).unwrap();
    crate::runner_service::save_checkpoint_references(&root, &std::collections::BTreeSet::new())
        .unwrap();
    let mut attempt = crate::pool_service_tests::ended_attempt();
    crate::runner_service::protect_attempt(&root, &attempt.id).unwrap();
    attempt.phase = wrq_runner::Phase::Running;
    attempt.cleaned = true;
    attempt.tree = root.join("archives/input");
    fs::create_dir_all(&attempt.tree).unwrap();
    fs::write(attempt.tree.with_extension("tar.gz"), "kept input archive").unwrap();
    fs::create_dir_all(runner.directory(&attempt.id)).unwrap();
    wrq_runner::save_attempt_to_db(&root.join("attempts"), &attempt).unwrap();
    let pending = root.join("attempts/checkpoints").join(&attempt.id);
    fs::create_dir_all(&pending).unwrap();
    let orphan = root.join("attempts/checkpoints/orphan");
    fs::create_dir(&orphan).unwrap();
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(
        pending.is_dir(),
        "protect publication before the attempt records its checkpoint"
    );
    assert!(!orphan.exists());
    attempt.phase = wrq_runner::Phase::Ended;
    attempt.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
    attempt.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: attempt.id.clone(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    // Older runners could expire the attempt log before the paused job was observed.
    let expired = root.join("attempts/expired");
    fs::create_dir_all(&expired).unwrap();
    fs::write(
        expired.join(&attempt.id),
        serde_json::to_vec(&attempt).unwrap(),
    )
    .unwrap();
    wrq_runner::delete_attempt_from_db(&root.join("attempts"), &attempt.id).unwrap();
    fs::write(expired.join("interrupted.new"), "incomplete publication").unwrap();
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(
        attempt.tree.is_dir(),
        "an older empty reference set must keep an unobserved accepted checkpoint"
    );
    crate::runner_service::save_checkpoint_references(
        &root,
        &std::collections::BTreeSet::from([attempt.id.clone()]),
    )
    .unwrap();
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(
        attempt.tree.is_dir(),
        "a kept checkpoint must retain its input tree after log expiration"
    );
    assert!(attempt.tree.with_extension("tar.gz").is_file());
    assert!(runner
        .checkpoint_directory(attempt.checkpoint.as_ref().unwrap())
        .unwrap()
        .is_dir());
    // Replayed old snapshots cannot retire an accepted checkpoint.
    crate::runner_service::protect_attempt(&root, &attempt.id).unwrap();
    crate::runner_service::save_checkpoint_references(&root, &std::collections::BTreeSet::new())
        .unwrap();
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(attempt.tree.is_dir(), "omission is not explicit retirement");
    crate::runner_service::retire_attempts(
        &root,
        &std::collections::BTreeSet::from([attempt.id.clone()]),
    )
    .unwrap();
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(!attempt.tree.exists(), "retired input tree must be pruned");
    assert!(
        !attempt.tree.with_extension("tar.gz").exists(),
        "retired input archive must be pruned"
    );
    assert!(!root.join("attempts/checkpoints").join(&attempt.id).exists());
    drop(runner);
    let runner = wrq_runner::Runner::new(root.join("attempts"), config).unwrap();
    assert_eq!(
        runner.recover_attempt(&attempt.id).unwrap().checkpoint,
        attempt.checkpoint
    );
}

/// Poll `check` until it answers `Ok`. The ceiling is generous because a loaded host starts a
/// container in tens of seconds; a timeout names what was awaited and what was last seen.
fn wait_for<T>(what: &str, mut check: impl FnMut() -> Result<T, String>) -> T {
    let ceiling = Duration::from_secs(120);
    let begin = Instant::now();
    loop {
        let seen = match check() {
            Ok(value) => return value,
            Err(seen) => seen,
        };
        assert!(
            begin.elapsed() < ceiling,
            "gave up after {}s waiting for {what}; last seen: {seen}",
            ceiling.as_secs()
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
    }
}

#[test]
fn an_empty_attempt_entry_is_read_by_the_maintenance_pass() {
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(root.path().join("attempts"), Default::default()).unwrap();
    let expired = root.path().join("attempts/expired/log-fixture");
    fs::create_dir_all(expired.parent().unwrap()).unwrap();
    fs::write(&expired, b"").unwrap();
    let error = crate::runner_service::retain_archives(root.path(), &runner).unwrap_err();
    assert!(
        error.to_string().contains("EOF while parsing a value"),
        "{error:#}"
    );
}

#[test]
fn docker_runner_retains_outcomes_and_collects_archives_without_a_coordinator() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let coordinator_root = root.join("client");
    fs::create_dir(&coordinator_root).unwrap();
    let runner_root = root.join("runner");
    fs::create_dir(&runner_root).unwrap();
    let (job, archive) = submitted(&coordinator_root);
    let topology = wrq_core::CpuTopology::parse(
        None,
        None,
        &[wrq_core::CpuFacts {
            id: 0,
            core_id: None,
            thread_siblings_list: None,
        }],
    )
    .unwrap();
    let config = wrq_runner::RunnerConfig {
        host: format!("runner-{}", root.file_name().unwrap().to_string_lossy()),
        topology: Some(topology.clone()),
        disk_device: Some("wrq_missing_device_751".into()),
        retention_age: Duration::ZERO,
        archive_retention_age: Duration::ZERO,
        disk_floor: 0,
        ..Default::default()
    };
    // Seed these before maintenance starts: direct writes bypass its archive lock.
    fs::create_dir_all(runner_root.join("attempts")).unwrap();
    crate::runner_service::protect_attempt(&runner_root, "checkpoint-1").unwrap();
    crate::runner_service::protect_attempt(&runner_root, "future-start").unwrap();
    let claim_store = wrq_runner::Runner::open(runner_root.join("attempts"), config.clone())
        .unwrap()
        .image_claims();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread_root = runner_root.clone();
    let task = std::thread::spawn(move || {
        crate::runner_service::serve_inner(
            &thread_root,
            config,
            ArchiveLimits::default(),
            &thread_stop,
            Duration::from_millis(100),
        )
        .unwrap();
    });
    wait_for("the runner socket", || {
        if runner_root.join("runner.sock").exists() {
            Ok(())
        } else {
            Err(format!("no runner.sock in {}", runner_root.display()))
        }
    });
    let call = |request: &RunnerRequest| {
        let mut out = Vec::new();
        crate::proxy(
            &runner_root,
            &request.verb,
            Cursor::new(serde_json::to_vec(request).unwrap()),
            &mut out,
        )
        .unwrap();
        serde_json::from_slice::<crate::runner_transport::RunnerReply>(&out).unwrap()
    };
    let check = RunnerRequest::new("runner-log-check", "log-fixture");
    assert_eq!(
        call(&check).log_state,
        Some(crate::historical_cache::Remote::Missing)
    );
    fs::create_dir_all(runner_root.join("attempts/expired")).unwrap();
    let fixture_path = runner_root.join("attempts/expired/log-fixture");
    let temporary = fixture_path.with_extension("new");
    let mut fixture = crate::pool_service_tests::ended_attempt();
    fixture.id = "log-fixture".into();
    fs::write(&temporary, serde_json::to_vec(&fixture).unwrap()).unwrap();
    fs::rename(&temporary, &fixture_path).unwrap();
    assert_eq!(
        call(&check).log_state,
        Some(crate::historical_cache::Remote::Expired)
    );
    let mut current = RunnerRequest::new("runner-info", "");
    current.version = wrq_core::PROTOCOL_VERSION;
    let reply = call(&current);
    assert_eq!(reply.version, wrq_core::PROTOCOL_VERSION);
    assert!(reply.error.is_none());
    // The reply tells the coordinator how much room the runner's filesystem has.
    assert!(reply.disk.iter().any(|space| space.total_bytes > 0));
    let writes = reply.disk_writes.unwrap();
    assert_eq!(writes.device, "wrq_missing_device_751");
    assert_eq!(writes.written_today_bytes, None);
    assert_eq!(reply.topology, Some(topology));
    let policy = reply.retention_policy.unwrap();
    assert_eq!(policy.retention_age_secs, 0);
    assert_eq!(policy.disk_floor_bytes, 0);
    assert_eq!(
        policy.log_cap_bytes,
        wrq_runner::RunnerConfig::default().log_cap
    );
    // The previous protocol is refused too: it reads a paused outcome as a string.
    let mut legacy = RunnerRequest::new("runner-info", "");
    legacy.version = wrq_core::PROTOCOL_VERSION - 1;
    assert!(call(&legacy)
        .error
        .unwrap()
        .contains("update the coordinator"));
    let mut incompatible = RunnerRequest::new("runner-info", "");
    incompatible.version = wrq_core::PROTOCOL_VERSION + 1;
    assert!(call(&incompatible)
        .error
        .unwrap()
        .contains("update the runner"));
    incompatible.version = wrq_core::PROTOCOL_VERSION - 2;
    assert!(call(&incompatible)
        .error
        .unwrap()
        .contains("update the coordinator"));
    assert_runner_retention_updates(&runner_root, &call);
    let inspected = || {
        Ok(std::collections::BTreeMap::from([(
            "key".into(),
            format!("sha256:{}", "a".repeat(64)),
        )]))
    };
    let first = claim_store.ready("discard", inspected).unwrap();
    let current = claim_store.ready("discard", inspected).unwrap();
    let mut discard = RunnerRequest::new("runner-discard-image-claim", "discard");
    discard.expected_host = call(&RunnerRequest::new("runner-info", "")).host;
    discard.images = Some(wrq_runner::PreparedImages {
        claim: Some(first),
        ..Default::default()
    });
    assert!(call(&discard).error.is_none());
    assert_eq!(
        claim_store.snapshot().unwrap().claims["discard"].token,
        current
    );
    discard.images.as_mut().unwrap().claim = Some(current);
    assert!(call(&discard).error.is_none());
    assert_eq!(
        claim_store.snapshot().unwrap().claims["discard"].phase,
        wrq_runner::ClaimPhase::Released
    );
    claim_store.ready("lost-reply", inspected).unwrap();
    let mut retain = RunnerRequest::new("runner-retain", "");
    retain.claim_coverage = call(&retain).claim_coverage;
    assert!(retain.claim_coverage.is_some());
    let later = claim_store.ready("later", inspected).unwrap();
    assert!(call(&retain).error.is_none());
    let snapshot = claim_store.snapshot().unwrap();
    assert!(!snapshot.claims.contains_key("lost-reply"));
    assert_eq!(snapshot.claims["later"].token, later);
    let mut request = RunnerRequest::new("runner-start", &job.id);
    request.job = Some(job.clone());
    request.archive = Some(archive);
    request.admission = Some(wrq_core::Admission {
        cpu_rounded_from: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
        id: wrq_core::JobId::new(&job.id),
        cpus: vec![0],
        borrowed: vec![],
        memory_mib: 128,
        tests_pool: None,
    });
    request.verb = "runner-claimed-start".into();
    let refused = call(&request);
    assert_eq!(
        serde_json::to_value(&refused).unwrap()["not_accepted"],
        true
    );
    assert!(refused.attempt.is_none());
    assert!(!runner_root.join("attempts").join(&job.id).exists());
    let attempts = runner_root.join("attempts");
    let accepted_path = attempts.join("accepted-attempts.json");
    let accepted = fs::read(&accepted_path).unwrap();
    let number = wrq_runner::highest_number(&attempts).unwrap();
    let key = "a".repeat(64);
    let old = claim_store.ready(&job.id, inspected).unwrap();
    let current = claim_store.ready(&job.id, inspected).unwrap();
    request.images = Some(wrq_runner::PreparedImages {
        project: format!("wrq-{}", job.id),
        keys: [("job".into(), key)].into(),
        claim: Some(old),
        ..Default::default()
    });
    assert!(
        call(&request).not_accepted,
        "superseded token must be refused"
    );
    request.images.as_mut().unwrap().claim = Some(current);
    assert!(
        call(&request).not_accepted,
        "absent scoped image must be refused"
    );
    assert_eq!(fs::read(&accepted_path).unwrap(), accepted);
    assert_eq!(wrq_runner::highest_number(&attempts).unwrap(), number);
    let replacement = wrq_runner::Runner::open(
        root.join("replacement"),
        wrq_runner::RunnerConfig {
            host: discard.expected_host.clone().unwrap(),
            ..Default::default()
        },
    )
    .unwrap();
    request.images.as_mut().unwrap().claim = Some(
        replacement
            .image_claims()
            .ready(&job.id, inspected)
            .unwrap(),
    );
    let foreign = call(&request);
    assert!(!foreign.not_accepted && !foreign.safe_to_release);
    assert_eq!(
        foreign.error.as_deref(),
        Some("claimed start belongs to a different runner instance")
    );
    request.images.as_mut().unwrap().claim = Some(claim_store.ready(&job.id, inspected).unwrap());
    request.job.as_mut().unwrap().tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "test".into(),
    });
    let unsupported = call(&request);
    assert!(unsupported.attempt.is_none());
    assert_eq!(
        unsupported.error.as_deref(),
        Some("claimed starts are for ordinary container jobs")
    );
    assert_eq!(wrq_runner::highest_number(&attempts).unwrap(), number);
    request.job.as_mut().unwrap().tla = None;
    request.images = None;
    request.verb = "runner-start".into();
    let reply = call(&request);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    let attempt = reply.attempt.unwrap();
    crate::pool_service::cache(&coordinator_root, &attempt, false).unwrap();
    let recover = RunnerRequest::new("runner-recover", &job.id);
    let expired = wait_for("the split runner to finish cleanup", || {
        let reply = call(&recover);
        assert!(!reply.expired, "split maintenance must not prune attempts");
        if let Some(attempt) = reply.attempt.as_ref().filter(|attempt| attempt.cleaned) {
            return Ok(attempt.clone());
        }
        Err(format!(
            "error {:?}, phase {:?}, outcome {:?}",
            reply.error,
            reply.attempt.as_ref().map(|attempt| &attempt.phase),
            reply.attempt.as_ref().map(|attempt| &attempt.outcome),
        ))
    });
    assert_eq!(expired.outcome, Some(wrq_runner::Outcome::Failed(23)));
    // Exercise compatibility with an expiration marker left by an older runner.
    let marker = runner_root.join("attempts/expired").join(&job.id);
    let mut facts = serde_json::to_value(&expired).unwrap();
    facts["log"] = serde_json::json!([]);
    let staging = marker.with_extension("new");
    fs::write(&staging, serde_json::to_vec(&facts).unwrap()).unwrap();
    fs::rename(&staging, &marker).unwrap();
    crate::pool_service::cache(&coordinator_root, &expired, true).unwrap();
    assert!(
        wrq_runner::attempt_version_readonly(&coordinator_root.join("attempts"), &job.id).is_none()
    );
    assert!(crate::http_logs::open(&coordinator_root, &job.id)
        .unwrap_err()
        .is::<crate::http_logs::Expired>());
    let page = call(&RunnerRequest::new("runner-logs", &job.id));
    assert!(page
        .logs
        .iter()
        .any(|line| line.text.contains("logs expired")));
    assert_eq!(
        call(&request).attempt.unwrap().started_ms,
        expired.started_ms
    );
    request.verb = "runner-claimed-start".into();
    let replay = call(&request);
    assert!(!replay.not_accepted);
    assert_eq!(replay.attempt.unwrap().started_ms, expired.started_ms);
    let retained = runner_root.join("attempts/expired").join(&job.id);
    let facts = fs::read(&retained).unwrap();
    fs::write(&retained, b"not valid JSON").unwrap();
    let uncertain = call(&request);
    fs::write(&retained, facts).unwrap();
    assert!(!uncertain.not_accepted && !uncertain.safe_to_release);
    assert!(uncertain.attempt.is_none() && uncertain.error.is_some());
    assert!(uncertain
        .error
        .as_deref()
        .unwrap()
        .starts_with("cannot recover the recorded attempt:"));
    wait_for("unreferenced inputs to expire", || {
        let count = fs::read_dir(runner_root.join("archives")).unwrap().count();
        if count == 0 {
            Ok(())
        } else {
            Err(format!("{count} archive entries left"))
        }
    });
    let missing = call(&RunnerRequest::new("runner-recover", "absent"));
    assert!(missing.error.is_some() && missing.safe_to_release);
    let invalid = call(&RunnerRequest::new("runner-recover", "../outside"));
    assert!(invalid.error.unwrap().contains("invalid job id"));
    stop.store(true, Ordering::Relaxed);
    task.join().unwrap();
    fs::remove_file(fixture_path).unwrap();
}

#[test]
fn claimed_start_checks_acceptance_evidence_without_maintenance() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (job, _) = submitted(dir.path());
    let root = dir.path().join("runner");
    let attempts = root.join("attempts");
    let runner =
        wrq_runner::Runner::open(attempts.clone(), wrq_runner::RunnerConfig::default()).unwrap();
    let mut request = RunnerRequest::new("runner-claimed-start", &job.id);
    request.job = Some(job.clone());
    let call = || {
        let (mut client, server) = UnixStream::pair().unwrap();
        writeln!(client, "{}", request.verb).unwrap();
        writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
        crate::runner_service::respond(
            &root,
            &runner,
            &AttemptLocks::default(),
            &RwLock::new(()),
            server,
            ArchiveLimits::default(),
        );
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes).unwrap();
        serde_json::from_slice::<crate::runner_transport::RunnerReply>(&bytes).unwrap()
    };
    let accepted = attempts.join("accepted-attempts.json");
    assert!(call().not_accepted, "genuinely absent acceptance evidence");
    crate::runner_service::protect_attempt(&root, &job.id).unwrap();
    let ids: std::collections::BTreeSet<String> =
        serde_json::from_slice(&fs::read(&accepted).unwrap()).unwrap();
    assert!(ids.contains(&job.id));
    assert!(!crate::runner_service::recorded_attempt(&attempts, &job.id).unwrap());
    let assert_uncertain = |reply: crate::runner_transport::RunnerReply| {
        assert!(!reply.not_accepted && !reply.safe_to_release);
        assert!(reply.attempt.is_none());
        assert!(reply
            .error
            .unwrap()
            .starts_with("cannot recover the recorded attempt"));
    };
    assert_uncertain(call());
    fs::remove_file(&accepted).unwrap();
    std::os::unix::fs::symlink("missing", &accepted).unwrap();
    assert_uncertain(call());
}

#[test]
fn claimed_start_record_probe_distinguishes_absence_from_metadata_error() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(!crate::runner_service::recorded_attempt(root.path(), "job").unwrap());
    fs::write(root.path().join("expired"), b"not a directory").unwrap();
    let error = crate::runner_service::recorded_attempt(root.path(), "job").unwrap_err();
    assert!(error.to_string().contains("check attempt record"));
}

fn assert_runner_retention_updates(
    runner_root: &std::path::Path,
    call: &impl Fn(&RunnerRequest) -> crate::runner_transport::RunnerReply,
) {
    let mut retain = RunnerRequest::new("runner-retain", "");
    retain.checkpoint_refs = std::collections::BTreeSet::from(["checkpoint-1".into()]);
    retain.live_attempts = std::collections::BTreeSet::from(["live-1".into()]);
    assert!(call(&retain).error.is_none());
    assert_eq!(
        serde_json::from_slice::<std::collections::BTreeSet<String>>(
            &fs::read(runner_root.join("attempts/checkpoint-references.json")).unwrap()
        )
        .unwrap(),
        retain.checkpoint_refs
    );
    assert_eq!(
        serde_json::from_slice::<std::collections::BTreeSet<String>>(
            &fs::read(runner_root.join("attempts/live-attempts.json")).unwrap()
        )
        .unwrap(),
        retain.live_attempts
    );
    retain.checkpoint_refs.clear();
    retain.live_attempts.clear();
    retain.retired_attempts = std::collections::BTreeSet::from(["checkpoint-1".into()]);
    assert!(call(&retain).error.is_none());
    for (name, expected) in [
        ("live-attempts", &retain.live_attempts),
        ("retired-attempts", &retain.retired_attempts),
    ] {
        assert_eq!(
            &serde_json::from_slice::<std::collections::BTreeSet<String>>(
                &fs::read(runner_root.join(format!("attempts/{name}.json"))).unwrap()
            )
            .unwrap(),
            expected
        );
    }
    assert_eq!(
        serde_json::from_slice::<std::collections::BTreeSet<String>>(
            &fs::read(runner_root.join("attempts/checkpoint-references.json")).unwrap()
        )
        .unwrap(),
        retain.checkpoint_refs
    );
    assert_eq!(
        serde_json::from_slice::<std::collections::BTreeSet<String>>(
            &fs::read(runner_root.join("attempts/accepted-attempts.json")).unwrap()
        )
        .unwrap(),
        std::collections::BTreeSet::from(["future-start".into()])
    );
}

#[test]
fn accepted_attempt_protection_accumulates_across_starts() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir_all(root.path().join("attempts")).unwrap();
    crate::runner_service::protect_attempt(root.path(), "attempt-1").unwrap();
    crate::runner_service::protect_attempt(root.path(), "attempt-2").unwrap();
    assert_eq!(
        serde_json::from_slice::<std::collections::BTreeSet<String>>(
            &fs::read(root.path().join("attempts/accepted-attempts.json")).unwrap()
        )
        .unwrap(),
        std::collections::BTreeSet::from(["attempt-1".into(), "attempt-2".into()])
    );
}

#[test]
fn the_prune_never_runs_while_the_same_image_is_being_admitted() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_runner::RunnerConfig {
        image_names: vec!["wrq-job:current".into()],
        ..Default::default()
    };
    let runner = Arc::new(wrq_runner::Runner::new(root.path().join("attempts"), config).unwrap());
    let maintenance = Arc::new(std::sync::RwLock::new(()));
    let admission = maintenance.read().unwrap();
    let before = fake.calls();
    let task = crate::runner_service::maintain(
        root.path().to_path_buf(),
        runner,
        Arc::clone(&maintenance),
        true,
    );
    let started = Instant::now();
    let mut retry = crate::docker_retry::DockerRetry::default();
    let fault = || Err(wrq_runner::Error::Docker("database unavailable".into()).into());
    assert!(!retry.finish("test maintenance", fault(), started).unwrap());
    assert!(!crate::runner_service::finish_maintenance(&mut retry, task).unwrap());
    assert!(retry.due(started + Duration::from_secs(1)));
    let error = retry
        .finish(
            "test maintenance",
            fault(),
            started + Duration::from_mins(10),
        )
        .unwrap_err();
    assert!(format!("{error:#}").contains("2 failures"));
    assert_eq!(fake.calls(), before);
    assert!(!root.path().join("versions/image-prune-schedule").exists());
    drop(admission);
}

#[test]
fn docker_runner_cancel_does_not_wait_for_an_unrelated_start_guard() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let maintenance = RwLock::new(());
    let locks = AttemptLocks::default();
    let build = maintenance.read().unwrap();
    let archive_lock = crate::runner_service::attempt_lock(&locks, "@archives").unwrap();
    let publication = archive_lock.lock().unwrap();
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    std::thread::scope(|scope| {
        let task = scope.spawn(|| {
            crate::runner_service::respond(
                root.path(),
                &runner,
                &locks,
                &maintenance,
                server,
                ArchiveLimits::default(),
            );
        });
        let request = RunnerRequest::new("runner-cancel", "absent");
        writeln!(client, "runner-cancel").unwrap();
        writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
        let mut bytes = Vec::new();
        let result = client.read_to_end(&mut bytes);
        drop(publication);
        drop(build);
        task.join().unwrap();
        result.expect("cancellation must respond while another start owns publication guards");
        let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
        assert!(
            reply.error.is_some(),
            "unknown attempt is reported promptly"
        );
    });
}

#[test]
fn docker_runner_reply_holds_only_facts_after_the_acknowledgement() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let records: Vec<_> = (1..=4)
        .map(|depth| crate::level_facts_tests::record("level", depth))
        .collect();
    let saved = crate::level_facts_tests::attempt_after("job-1", 0, &records);
    wrq_runner::save_attempt_to_db(&root.path().join("attempts"), &saved).unwrap();
    let maintenance = RwLock::new(());
    let locks = AttemptLocks::default();
    for (acknowledged, sequences) in [(0, vec![1, 2, 3, 4]), (3, vec![4]), (4, vec![])] {
        let (mut client, server) = UnixStream::pair().unwrap();
        let mut request = RunnerRequest::new("runner-poll", "job-1");
        request.acknowledged = acknowledged;
        writeln!(client, "runner-poll").unwrap();
        writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
        let mut bytes = Vec::new();
        std::thread::scope(|scope| {
            let task = scope.spawn(|| {
                crate::runner_service::respond(
                    root.path(),
                    &runner,
                    &locks,
                    &maintenance,
                    server,
                    ArchiveLimits::default(),
                );
            });
            client.read_to_end(&mut bytes).unwrap();
            task.join().unwrap();
        });
        let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
        let sent: Vec<u64> = reply
            .attempt
            .unwrap()
            .level_facts
            .iter()
            .map(|wrq_runner::RunnerFact::Level { sequence, .. }| *sequence)
            .collect();
        assert_eq!(sent, sequences, "acknowledged {acknowledged}");
    }
}

#[test]
fn runner_load_freeze_reports_elapsed_duration_not_its_wall_clock() {
    let mut clock = wrq_runner::FreezeTime::default();
    crate::runner_service::report_frozen_duration(&mut clock, 480_000);
    assert_eq!(clock.observed_elapsed_ms, None);
    clock.since_ms = Some(480_000);
    clock.total_ms = 10_000;
    crate::runner_service::report_frozen_duration(&mut clock, 590_000);
    assert_eq!(clock.observed_elapsed_ms, Some(120_000));
}

#[test]
fn docker_runner_freeze_unfreeze_and_pause_are_runner_verbs_that_name_a_missing_attempt() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let (maintenance, locks) = (RwLock::new(()), AttemptLocks::default());
    for verb in [
        "runner-freeze",
        "runner-unfreeze",
        "runner-pause",
        crate::runner_transport::LOAD_FREEZE,
        crate::runner_transport::LOAD_THAW,
    ] {
        let (mut client, server) = UnixStream::pair().unwrap();
        std::thread::scope(|scope| {
            let task = scope.spawn(|| {
                crate::runner_service::respond(
                    root.path(),
                    &runner,
                    &locks,
                    &maintenance,
                    server,
                    ArchiveLimits::default(),
                );
            });
            let mut request = RunnerRequest::new(verb, "absent");
            request.expected_host = Some(runner.config().host.clone());
            request.freeze_revision = Some(0);
            writeln!(client, "{verb}").unwrap();
            writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
            let mut bytes = Vec::new();
            client.read_to_end(&mut bytes).unwrap();
            task.join().unwrap();
            let reply: crate::runner_transport::RunnerReply =
                serde_json::from_slice(&bytes).unwrap();
            let error = reply.error.unwrap();
            assert!(!error.contains("unknown runner verb"), "{verb}: {error}");
        });
    }
}

#[test]
fn docker_runner_pruning_drops_the_checkpoint_of_an_ended_attempt_the_coordinator_released() {
    let _docker = wrq_runner::MockEngine::install();
    let directory = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(directory.path()).unwrap();
    let config = wrq_runner::RunnerConfig {
        host: format!("ended-{}", root.file_name().unwrap().to_string_lossy()),
        ..Default::default()
    };
    let runner = wrq_runner::Runner::new(root.join("attempts"), config).unwrap();
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.cleaned = true;
    attempt.outcome = Some(wrq_runner::Outcome::Error("engine fault".into()));
    attempt.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: attempt.id.clone(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    attempt.tree = root.join("archives/input");
    fs::create_dir_all(runner.directory(&attempt.id)).unwrap();
    wrq_runner::save_attempt_to_db(&root.join("attempts"), &attempt).unwrap();
    let snapshot = root.join("attempts/checkpoints").join(&attempt.id);
    fs::create_dir_all(&snapshot).unwrap();
    // Before the coordinator ever named references, the attempt's own record keeps it.
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(snapshot.is_dir());
    // The coordinator names none: the job ended, so nobody keeps this checkpoint on purpose.
    crate::runner_service::save_checkpoint_references(&root, &std::collections::BTreeSet::new())
        .unwrap();
    crate::runner_service::retire_attempts(
        &root,
        &std::collections::BTreeSet::from([attempt.id.clone()]),
    )
    .unwrap();
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(!snapshot.exists(), "an ended job's checkpoint is removed");
    assert!(
        runner.has_attempt(&attempt.id).unwrap(),
        "its outcome record stays within retention"
    );
}

/// Send one request to the runner service over a socket pair and read its reply.
pub(crate) fn respond_to(
    root: &std::path::Path,
    runner: &wrq_runner::Runner,
    request: &RunnerRequest,
) -> crate::runner_transport::RunnerReply {
    respond_json(
        root,
        runner,
        &AttemptLocks::default(),
        &serde_json::to_value(request).unwrap(),
    )
}

fn respond_json(
    root: &std::path::Path,
    runner: &wrq_runner::Runner,
    locks: &AttemptLocks,
    request: &serde_json::Value,
) -> crate::runner_transport::RunnerReply {
    use std::io::{Read, Write};
    let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
    writeln!(client, "{}", request["verb"].as_str().unwrap()).unwrap();
    writeln!(client, "{}", request.to_string()).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            crate::runner_service::respond(
                root,
                runner,
                locks,
                &std::sync::RwLock::new(()),
                server,
                ArchiveLimits::default(),
            );
        });
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    })
}

#[test]
fn pool_start_preparation_timeout_survives_a_lost_reply() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let open =
        || wrq_runner::Runner::new(root.path().join("attempts"), Default::default()).unwrap();
    let runner = open();
    let error = "docker volume create wrq-job: still running after 600s";
    for (id, verb) in [
        ("plain", "runner-start"),
        ("claimed", crate::runner_transport::CLAIMED_START),
        ("fenced", crate::runner_transport::FENCED_CLAIMED_START),
    ] {
        let start = RunnerRequest::new(verb, id);
        // The original start fault arrives after the caller stops reading its reply.
        let timeout =
            wrq_runner::Error::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, error));
        let _lost =
            crate::runner_service::start_reply(
                root.path(),
                &runner,
                &start,
                || Err(timeout.into()),
            )
            .unwrap();
    }
    // The ordinary start records acceptance before preparation. Both records
    // survive restart even though no attempt state was ever written.
    fs::write(
        root.path().join("attempts/accepted-attempts.json"),
        r#"["plain","accepted-only"]"#,
    )
    .unwrap();
    drop(runner);

    let runner = open();
    for id in ["plain", "claimed", "fenced"] {
        for verb in ["runner-recover", "runner-poll", "runner-start"] {
            let reply = respond_to(root.path(), &runner, &RunnerRequest::new(verb, id));
            assert_eq!(reply.error.as_deref(), Some(error));
            assert!(reply.safe_to_release && reply.lent_create_settled);
        }
    }
    let close = |id: &str| {
        let mut request = RunnerRequest::new(crate::runner_transport::CLOSE_START, id);
        request.expected_host = Some(runner.config().host.clone());
        request.start_confirmation_instance = Some(runner.instance().into());
        respond_to(root.path(), &runner, &request)
    };
    let poll = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-poll", "accepted-only"),
    );
    assert!(!poll.lent_create_settled);
    let uncertain = close("accepted-only");
    assert!(uncertain.closed_start.is_none() && !uncertain.safe_to_release);
    let pending = root.path().join("attempts/lent-create-plain");
    fs::write(&pending, "prior-boot").unwrap();
    let unsettled = close("plain");
    assert!(unsettled.closed_start.is_none() && !unsettled.safe_to_release);
    fs::remove_file(pending).unwrap();
    let closed = close("plain");
    assert!(closed.error.is_none(), "{:?}", closed.error);
    assert!(matches!(
        closed.closed_start,
        Some(crate::runner_transport::ClosedStart::NotStarted)
    ));
    let late = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-start", "plain"),
    );
    assert!(late.error.unwrap().contains("fenced against start"));
    assert!(!fake
        .calls()
        .iter()
        .any(|call| call.contains("volume create")));
}

#[test]
fn pool_start_preparation_timeout_recovery_cannot_settle_an_in_flight_start() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(root.path().join("attempts"), Default::default()).unwrap();
    let locks = AttemptLocks::default();
    let id = "preparing";
    let lock = crate::runner_service::attempt_lock(&locks, id).unwrap();
    let _starting = lock.lock().unwrap();
    for verb in ["runner-recover", "runner-poll"] {
        let request = serde_json::to_value(RunnerRequest::new(verb, id)).unwrap();
        let reply = respond_json(root.path(), &runner, &locks, &request);
        assert!(
            !reply.safe_to_release,
            "an in-flight start has no terminal result yet"
        );
    }
}

#[test]
fn start_confirmation_fence_survives_restart_and_refuses_late_starts() {
    let docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let open = || {
        wrq_runner::Runner::open(root.join("attempts"), wrq_runner::RunnerConfig::default())
            .unwrap()
    };
    let runner = open();
    let mut start = confirmation_start(&root, &runner);
    let mut close = RunnerRequest::new("runner-close-start", &start.id);
    close.expected_host.clone_from(&start.expected_host);
    close.start_confirmation_instance = Some(runner.instance().into());
    let info = respond_to(&root, &runner, &RunnerRequest::new("runner-info", ""));
    assert_eq!(
        serde_json::to_value(info).unwrap()["start_confirmation_fence"],
        true
    );
    let mut close_wire = serde_json::to_value(&close).unwrap();
    close_wire["start_confirmation_instance"] = "replaced-instance".into();
    let wrong = respond_json(&root, &runner, &AttemptLocks::default(), &close_wire);
    assert!(wrong.error.unwrap().contains("instance mismatch"));
    assert!(wrong.closed_start.is_none() && !wrong.safe_to_release);
    assert!(!root.join(format!("closed-start-{}", start.id)).exists());
    let locks = AttemptLocks::default();
    let lock = crate::runner_service::attempt_lock(&locks, &start.id).unwrap();
    let starting = lock.lock().unwrap();
    let busy = respond_json(
        &root,
        &runner,
        &locks,
        &serde_json::to_value(&close).unwrap(),
    );
    assert!(busy.error.unwrap().contains("attempt lock busy"));
    assert!(busy.closed_start.is_none() && !busy.safe_to_release);
    drop(starting);
    assert_close_state(&root, &runner, &close, "not_started");
    drop(runner);

    let runner = open();
    for verb in ["runner-start", "runner-claimed-start", "runner-model-start"] {
        start.verb = verb.into();
        start.model_dispatch_instance =
            (verb == "runner-model-start").then(|| runner.instance().into());
        let reply = respond_to(&root, &runner, &start);
        assert!(reply.error.unwrap().contains("fenced against start"));
    }
    assert_close_state(&root, &runner, &close, "not_started");

    let job = start.job.as_mut().unwrap();
    job.attempt_number += 1;
    start.id = job.attempt_id();
    start.verb = "runner-start".into();
    start.model_dispatch_instance = None;
    let mut wire = serde_json::to_value(&start).unwrap();
    wire["start_confirmation_instance"] = runner.instance().into();
    wire["start_confirm_budget_secs"] = 0.into();
    let mut not_a_start = wire.clone();
    not_a_start["verb"] = "runner-poll".into();
    let refused = respond_json(&root, &runner, &locks, &not_a_start);
    assert!(refused
        .error
        .unwrap()
        .contains("requires a start or placement prepare"));
    let reply = respond_json(&root, &runner, &locks, &wire);
    assert!(reply.error.unwrap().contains("start confirmation budget"));
    close.id = start.id.clone();

    // A newer request cannot extend a receipt whose preparation budget has expired.
    runner
        .stage_start_confirmation(&start.id, Instant::now(), 0)
        .unwrap();
    wire["start_confirm_budget_secs"] = 60.into();
    let reply = respond_json(&root, &runner, &locks, &wire);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    let attempt = reply.attempt.unwrap();
    assert!(
        matches!(attempt.outcome, Some(wrq_runner::Outcome::Error(ref error)) if error.contains("start confirmation budget")),
        "{:?}",
        attempt.outcome
    );
    assert!(!docker
        .calls()
        .iter()
        .any(|call| call.contains(" start job")));
    assert_close_state(&root, &runner, &close, "finished_and_cleaned_up");
}

#[test]
fn start_confirmation_close_recovers_a_lost_start_reply_without_launching_again() {
    let docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runner =
        wrq_runner::Runner::open(root.join("attempts"), wrq_runner::RunnerConfig::default())
            .unwrap();
    let mut start = confirmation_start(&root, &runner);
    let job = start.job.as_mut().unwrap();
    job.attempt_number += 1;
    start.id = job.attempt_id();
    let mut wire = serde_json::to_value(&start).unwrap();
    wire["start_confirmation_instance"] = runner.instance().into();
    wire["start_confirm_deadline_ms"] = 1.into(); // Wall time is not launch authority.
    wire["start_confirm_budget_secs"] = 60.into();
    let lost = respond_json(&root, &runner, &AttemptLocks::default(), &wire);
    assert!(lost.error.is_none(), "{:?}", lost.error);
    let attempt = lost.attempt.unwrap();
    assert_eq!(attempt.id, start.id);
    assert_eq!(
        attempt.phase,
        wrq_runner::Phase::Running,
        "{:?}",
        attempt.outcome
    );

    drop(runner);
    let runner =
        wrq_runner::Runner::open(root.join("attempts"), wrq_runner::RunnerConfig::default())
            .unwrap();
    let stale = respond_json(&root, &runner, &AttemptLocks::default(), &wire);
    assert!(stale.error.unwrap().contains("receipt lost on restart"));
    assert!(stale.attempt.is_none() && !stale.safe_to_release);
    let mut close = RunnerRequest::new("runner-close-start", &start.id);
    close.expected_host.clone_from(&start.expected_host);
    close.start_confirmation_instance = Some(runner.instance().into());
    let launches = || {
        docker
            .calls()
            .iter()
            .filter(|call| call.contains(" start job"))
            .count()
    };
    let initial = launches();
    assert_eq!(initial, 1);
    let live = assert_close_state(&root, &runner, &close, "running");
    assert_eq!(live.attempt.unwrap().phase, wrq_runner::Phase::Running);
    let repeat = respond_json(&root, &runner, &AttemptLocks::default(), &wire);
    assert!(repeat.error.unwrap().contains("fenced against start"));
    assert_eq!(launches(), initial);
    let main = attempt.main_container_id.unwrap();
    docker.mark_exited(&main);
    let stale = respond_to(&root, &runner, &close);
    assert!(stale.closed_start.is_none() && !stale.safe_to_release);
    runner.poll(&start.id).unwrap();
    assert_close_state(&root, &runner, &close, "finished_and_cleaned_up");
}

fn assert_close_state(
    root: &std::path::Path,
    runner: &wrq_runner::Runner,
    request: &RunnerRequest,
    state: &str,
) -> crate::runner_transport::RunnerReply {
    let reply = respond_to(root, runner, request);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    assert_eq!(serde_json::to_value(&reply).unwrap()["closed_start"], state);
    reply
}

fn confirmation_start(root: &std::path::Path, runner: &wrq_runner::Runner) -> RunnerRequest {
    let mut coordinator = crate::Coordinator::open(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::pool_config_tests::pool(&["linux/amd64"]).hosts["0"]
            .ledger
            .config()
            .clone(),
        0,
    )
    .unwrap();
    let mut submission = crate::coordinator_tests::submission();
    submission.archive = sleeping_archive();
    let mut job = coordinator.submit(&submission, 0).unwrap();
    let admission = coordinator.state.ledger.admit_next().unwrap();
    job.cpu_ids = admission.cpus.clone();
    let mut start = RunnerRequest::new("runner-start", &job.attempt_id());
    start.expected_host = Some(runner.config().host.clone());
    start.job = Some(job);
    start.admission = Some(admission);
    start.archive = Some(submission.archive);
    start
}

#[test]
fn runner_model_non_start_is_durable_and_refuses_delayed_start() {
    let docker = wrq_runner::MockEngine::install();
    let _ = docker.tla_image(Some(std::path::Path::new("/bin/true")));
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let open =
        || wrq_runner::Runner::open(root.path().join("attempts"), Default::default()).unwrap();
    let runner = open();
    let coordinator_root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open(
        crate::SqliteStore::open(&coordinator_root.path().join("state.sqlite")).unwrap(),
        coordinator_root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]).hosts["0"]
            .ledger
            .config()
            .clone(),
        120_000,
    )
    .unwrap();
    let submission = crate::coordinator_tests::tla_submission();
    let job = coordinator.submit(&submission, 0).unwrap();
    let size = coordinator
        .state
        .ledger
        .config()
        .size(job.size.unwrap())
        .clone();
    let admission = coordinator.state.ledger.admit_next().unwrap();
    let id = job.attempt_id();
    let mut close = RunnerRequest::new("runner-recover", &id);
    close.expected_host = Some(runner.config().host.clone());
    close.model_dispatch_instance = Some("replacement".into());
    let wrong = respond_to(root.path(), &runner, &close);
    assert!(wrong.error.unwrap().contains("instance mismatch"));
    assert!(wrong.model_never_started.is_none());
    close.model_dispatch_instance = Some(runner.instance().into());
    let proof = respond_to(root.path(), &runner, &close);
    assert_eq!(proof.model_never_started.as_deref(), Some(id.as_str()));
    assert_eq!(proof.error, None);
    drop(runner);

    let runner = open();
    let mut start = close.clone();
    start.verb = crate::runner_transport::MODEL_START.into();
    start.job = Some(job.clone());
    let mut legacy = start.clone();
    legacy.verb = "runner-start".into();
    legacy.model_dispatch_instance = None;
    for request in [&start, &legacy] {
        let delayed = respond_to(root.path(), &runner, request);
        assert!(delayed.error.unwrap().contains("fenced against start"));
    }
    assert_eq!(
        respond_to(root.path(), &runner, &close).model_never_started,
        Some(id)
    );

    // A start reached Compose. Lose its facts without retiring its acceptance record.
    let mut next = job;
    next.attempt_number += 1;
    next.cpu_ids = admission.cpus.clone();
    start.id = next.attempt_id();
    start.job = Some(next);
    start.size = Some(size);
    start.admission = Some(admission);
    start.archive = Some(submission.archive);
    let accepted = respond_to(root.path(), &runner, &start);
    assert!(accepted.error.is_none(), "{:?}", accepted.error);
    std::fs::read(root.path().join(format!("model-dispatch-{}", start.id))).unwrap();
    runner.cancel(&start.id).unwrap();
    let db = wrq_runner::SqliteAttemptDb::open(&root.path().join("attempts")).unwrap();
    wrq_runner::AttemptStore::delete_attempt(&db, &start.id).unwrap();
    wrq_runner::AttemptLogStore::delete_logs(&db, &start.id).unwrap();
    drop(runner);
    let runner = open();
    close.id = start.id.clone();
    let recovered = respond_to(root.path(), &runner, &close);
    assert!(recovered.error.is_some());
    assert!(recovered.model_never_started.is_none());
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = start.id.clone();
    attempt.host = runner.config().host.clone();
    attempt.phase = wrq_runner::Phase::Running;
    wrq_runner::save_attempt_to_db(&root.path().join("attempts"), &attempt).unwrap();
    for request in [&close, &start] {
        let reply = respond_to(root.path(), &runner, request);
        assert!(reply.model_never_started.is_none());
        assert_eq!(reply.attempt.unwrap().phase, wrq_runner::Phase::Running);
    }
    // A pre-fence runner could already have saved this attempt.
    std::fs::remove_file(root.path().join(format!("model-dispatch-{}", start.id))).unwrap();
    let observed = respond_to(root.path(), &runner, &close);
    assert!(observed.model_never_started.is_none());
    assert_eq!(observed.attempt.unwrap().phase, wrq_runner::Phase::Running);
}

#[test]
fn runner_cpu_load_answers_without_inventory_or_a_job_id() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let before = fake.calls();
    let reply = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new(crate::runner_transport::CPU_LOAD, ""),
    );
    assert_eq!(reply.error, None);
    assert_eq!(reply.host.as_deref(), Some(runner.config().host.as_str()));
    assert_eq!(reply.cpu_loads, wrq_core::CpuLoads::new());
    assert_eq!(fake.calls(), before);
}

#[test]
fn a_retain_reply_names_the_instance_and_highest_start_number_and_keeps_the_snapshots_coverage() {
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    for id in ["first", "second", "first"] {
        crate::runner_service::protect_attempt(root.path(), id).unwrap();
    }
    let mut retain = RunnerRequest::new("runner-retain", "");
    let reply = respond_to(root.path(), &runner, &retain);
    assert_eq!(
        reply.coverage,
        Some(wrq_runner::Coverage {
            instance: runner.instance().into(),
            number: 2,
        })
    );
    let saved = root.path().join("attempts/snapshot-coverage.json");
    assert!(!saved.exists(), "a snapshot without coverage keeps none");
    retain.coverage = reply.coverage;
    respond_to(root.path(), &runner, &retain);
    assert!(saved.is_file());
    retain.coverage = None;
    respond_to(root.path(), &runner, &retain);
    assert!(!saved.exists());
}

fn sleeping_archive() -> String {
    use base64::Engine;
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    let compose = b"services:\n  job:\n    image: alpine:3.20\n    command: ['sleep', '300']\n";
    let mut header = tar::Header::new_gnu();
    header.set_size(compose.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "compose.yml", &compose[..])
        .unwrap();
    base64::engine::general_purpose::STANDARD.encode(tar.into_inner().unwrap().finish().unwrap())
}

#[test]
fn docker_a_pool_runner_samples_its_containers_and_hands_the_last_reading_to_the_coordinator() {
    let docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let coordinator_root = root.join("client");
    fs::create_dir(&coordinator_root).unwrap();
    let runner_root = root.join("runner");
    fs::create_dir(&runner_root).unwrap();
    let (job, _) = submitted(&coordinator_root);
    let config = wrq_runner::RunnerConfig {
        host: format!("samples-{}", root.file_name().unwrap().to_string_lossy()),
        ..Default::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread_root = runner_root.clone();
    // Maintenance (which also samples) is an hour away: only the sampler thread reads.
    let task = std::thread::spawn(move || {
        crate::runner_service::serve_inner(
            &thread_root,
            config,
            ArchiveLimits::default(),
            &thread_stop,
            Duration::from_secs(3600),
        )
        .unwrap();
    });
    wait_for("the runner service up", || {
        let ready =
            crate::Startup::read(&runner_root).is_some_and(|status| status.step == "service up");
        if ready && runner_root.join("runner.sock").exists() {
            Ok(())
        } else {
            Err("runner not ready".to_owned())
        }
    });
    let call = |request: &RunnerRequest| {
        let mut out = Vec::new();
        crate::proxy(
            &runner_root,
            &request.verb,
            Cursor::new(serde_json::to_vec(request).unwrap()),
            &mut out,
        )
        .unwrap();
        serde_json::from_slice::<crate::runner_transport::RunnerReply>(&out).unwrap()
    };
    let mut start = RunnerRequest::new("runner-start", &job.id);
    start.job = Some(job.clone());
    start.archive = Some(sleeping_archive());
    start.admission = Some(wrq_core::Admission {
        cpu_rounded_from: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
        id: wrq_core::JobId::new(&job.id),
        cpus: vec![0],
        borrowed: vec![],
        memory_mib: 128,
        tests_pool: None,
    });
    let reply = call(&start);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    let container = format!("{}-job-1", reply.attempt.unwrap().project_name);
    docker.set_memory_use(&container, 4 << 20);
    docker.set_cpu_usec(&container, 2_000_000);
    let poll = RunnerRequest::new("runner-poll", &job.id);
    let mut samples = Vec::new();
    wait_for("a reading of the running container", || {
        let attempt = call(&poll).attempt.unwrap();
        samples.extend(attempt.usage.samples);
        (attempt.usage.memory > 0)
            .then_some(())
            .ok_or_else(|| "no reading yet".to_owned())
    });
    let inspect: serde_json::Value =
        serde_json::from_str(&docker.docker(&["inspect", &container]).text()).unwrap();
    let container_id = inspect[0]["Id"].as_str().unwrap();
    let recovered = call(&RunnerRequest::new("runner-recover", &job.id))
        .attempt
        .unwrap();
    assert!(recovered.usage.running_container_ids.is_none());
    remote_poll_admission(&root, call(&poll).attempt.unwrap(), container_id);
    docker.docker(&["stop", "--time", "0", &container]);
    let last = wait_for("the final sample", || {
        samples.extend(call(&poll).attempt.unwrap().usage.samples);
        samples
            .iter()
            .find(|sample| sample.final_sample)
            .cloned()
            .ok_or_else(|| format!("{} samples, none final", samples.len()))
    });
    assert_eq!(
        (last.usage_usec, last.memory_usage),
        (Some(2_000_000), 4 << 20)
    );
    stop.store(true, Ordering::Relaxed);
    task.join().unwrap();
}

fn remote_poll_admission(
    root: &std::path::Path,
    mut attempt: wrq_runner::Attempt,
    container_id: &str,
) {
    use crate::sample_store::SampleStore;
    let path = root.join("load");
    fs::create_dir(&path).unwrap();
    let mut coordinator = crate::fixtures::basic(&path).unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true\n[admit_by_history]\ncpu_min_attempts=1\n").unwrap();
    coordinator.state.ledger.reload(config);
    coordinator
        .state
        .ledger
        .observe_cpu_loads([(0, [0.0; 2]), (1, [0.0; 2])].into(), attempt.started_ms);
    coordinator.state.ledger.admit_next().unwrap();
    let now = attempt.started_ms + 400_000;
    attempt.usage.samples = vec![wrq_runner::WireSample {
        container_id: container_id.into(),
        job_id: "job-1".into(),
        ts_ms: now,
        interval_ms: Some(10_000),
        cpu_usage: 100,
        ..Default::default()
    }];
    attempt.usage.cpu_millis = 100;
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    let key = coordinator.state.jobs["job-1"].figures_key().unwrap();
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        let figures = crate::run_figures::RunFigures {
            cpu_mean: 0.1,
            cpu_median: 0.1,
            cpu_p90: 0.5,
            cpu_peak: 0.5,
            memory_peak: 0,
            throttled_usec: 0,
            frozen_usec: 0,
            contended_share: Some(0.0),
            memory_summed: false,
        };
        store
            .save_figures("history", 0, Some(&key), "passed", 1, &figures)
            .unwrap();
        store.store_profile("history", 0, &[Some(0.1); 70]).unwrap();
    }
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-2").unwrap(),
        now,
    )
    .unwrap();
    coordinator
        .state
        .ledger
        .observe_cpu_loads([(0, [10.0; 2]), (1, [10.0; 2])].into(), now);
    crate::admission_cpu::refresh_load_demand(&mut coordinator, now);
    assert!(
        coordinator.state.ledger.admit_next().is_some(),
        "there is room for the declaration after the ramp"
    );
}

#[test]
fn recovery_absence_names_the_replacement_instance_not_the_containers_owner() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let original =
        wrq_runner::Runner::open(dir.path().join("original"), Default::default()).unwrap();
    let replacement =
        wrq_runner::Runner::open(dir.path().join("replacement"), Default::default()).unwrap();
    assert_ne!(original.instance(), replacement.instance());
    let labels = format!(
        "create --name surviving --label wrq.managed=true --label wrq.component=job --label wrq.runner={} --label wrq.host=local --label wrq.job=missing alpine:3.20 sleep 300",
        original.instance()
    );
    assert_eq!(
        fake.docker(&labels.split_whitespace().collect::<Vec<_>>())
            .code,
        0
    );
    let request = RunnerRequest::new("runner-recover", "missing");
    let reply = respond_to(dir.path(), &replacement, &request);
    assert_eq!(reply.host.as_deref(), Some("local"));
    assert!(reply.safe_to_release);
    assert_eq!(reply.instance.as_deref(), Some(replacement.instance()));
    assert_eq!(original.resources("missing").unwrap().len(), 1);
    assert!(!respond_to(dir.path(), &original, &request).safe_to_release);
    assert_eq!(fake.docker(&["rm", "--force", "surviving"]).code, 0);
}

#[test]
fn pool_lent_cleanup_proof_survives_a_lost_reply_and_runner_restart() {
    let fake = wrq_runner::MockEngine::install();
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let root = temp.path().canonicalize().unwrap();
    let attempts = root.join("attempts");
    let open =
        || wrq_runner::Runner::open(attempts.clone(), wrq_runner::RunnerConfig::default()).unwrap();
    let runner = open();
    let mut request = RunnerRequest::new("runner-recover", "missing-lent");
    request.expected_host = Some(runner.config().host.clone());
    request.check_lent_create = true;
    assert!(!respond_to(&root, &runner, &request).lent_create_settled);
    fs::write(attempts.join("lent-create-missing-lent"), "prior-boot").unwrap();
    let labels = format!(
        "create --name lent-survivor --label wrq.managed=true --label wrq.component=job --label wrq.runner={} --label wrq.host=local --label wrq.job=missing-lent alpine:3.20 sleep 300",
        runner.instance()
    );
    assert_eq!(
        fake.docker(&labels.split_whitespace().collect::<Vec<_>>())
            .code,
        0
    );

    let mut close = RunnerRequest::new("runner-close-start", &request.id);
    close.expected_host.clone_from(&request.expected_host);
    close.start_confirmation_instance = Some(runner.instance().into());
    let uncertain = respond_to(&root, &runner, &close);
    assert!(uncertain.error.unwrap().contains("cleanup not confirmed"));
    assert!(uncertain.closed_start.is_none() && !uncertain.safe_to_release);

    let lost = respond_to(&root, &runner, &request);
    assert!(lost.lent_create_settled && lost.attempt.is_none());
    assert_eq!(fake.docker(&["inspect", "lent-survivor"]).code, 1);
    drop(runner);
    let runner = open();
    let retried = respond_to(&root, &runner, &request);
    assert!(
        retried.lent_create_settled && retried.attempt.is_none(),
        "retry after lost reply: {:?}",
        retried.error
    );
    assert_close_state(&root, &runner, &close, "finished_and_cleaned_up");
}

#[test]
fn pool_cpuset_moves_are_ordered_after_restart_and_scoped_to_one_attempt() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (job, _) = submitted(&root);
    let pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let open = |host: &str| {
        wrq_runner::Runner::open(
            root.join(host).join("attempts"),
            wrq_runner::RunnerConfig {
                host: host.into(),
                tla_cpus: vec![8],
                ..Default::default()
            },
        )
        .unwrap()
    };
    let start = |runner: &wrq_runner::Runner, lent: bool| {
        let mut request = RunnerRequest::new("runner-start", &job.id);
        request.job = Some(job.clone());
        request.archive = Some(sleeping_archive());
        request.admission = Some(wrq_core::Admission {
            cpu_rounded_from: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
            id: wrq_core::JobId::new(&job.id),
            cpus: vec![0],
            borrowed: vec![],
            memory_mib: 128,
            tests_pool: lent.then_some(wrq_core::TestsShare {
                ids: vec![8],
                cpus: 1,
                lent,
            }),
        });
        let runner_root = root.join(&runner.config().host);
        if lent {
            let mut wrong = request.clone();
            wrong.expected_host = Some(runner.config().host.clone());
            wrong
                .admission
                .as_mut()
                .unwrap()
                .tests_pool
                .as_mut()
                .unwrap()
                .ids = vec![9];
            assert!(respond_to(&runner_root, runner, &wrong)
                .error
                .unwrap()
                .contains("TLA CPUs"));
            request.expected_host = Some(runner.config().host.clone());
        }
        let reply = respond_to(&runner_root, runner, &request);
        assert!(reply.error.is_none(), "{:?}", reply.error);
        assert_eq!(reply.lent_create_settled, lent);
        assert_eq!(reply.attempt.unwrap().phase, wrq_runner::Phase::Running);
        runner.resources(&job.id).unwrap().pop().unwrap()
    };
    let mut hosts = pool.hosts.keys();
    let host = hosts.next().unwrap();
    let first = open(host);
    let second = open(hosts.next().unwrap());
    let first_id = start(&first, true);
    let second_id = start(&second, false);
    let sidecar = "move-sidecar";
    let create = format!(
        "create --name {sidecar} --label wrq.managed=true --label wrq.component=job --label wrq.runner={} --label wrq.host={host} --label wrq.job={} alpine:3.20 sleep 300",
        first.instance(),
        job.id
    );
    assert_eq!(
        fake.docker(&create.split_whitespace().collect::<Vec<_>>())
            .code,
        0
    );
    let mut request =
        serde_json::to_value(RunnerRequest::new("runner-move-cpuset", &job.id)).unwrap();
    request["expected_host"] = serde_json::json!(host);
    request["placement_move"] =
        serde_json::json!({"instance":first.instance(), "generation":2, "cpus":[8,9], "lent":true});
    let call = |runner: &wrq_runner::Runner, request: &serde_json::Value| {
        respond_json(
            &root.join(&runner.config().host),
            runner,
            &AttemptLocks::default(),
            request,
        )
    };
    assert!(call(&second, &request)
        .error
        .unwrap()
        .contains("host mismatch"));
    let mut wrong = request.clone();
    wrong["placement_move"]["instance"] = serde_json::json!(second.instance());
    assert!(call(&first, &wrong).error.unwrap().contains("instance"));
    let mut invalid = request.clone();
    invalid["placement_move"]["cpus"] = serde_json::json!([]);
    assert!(call(&first, &invalid)
        .error
        .unwrap()
        .contains("positive generation and CPUs"));
    let record = first.directory(&job.id).join("placement.json");
    fs::create_dir(&record).unwrap();
    assert!(call(&first, &request).error.is_some());
    fs::remove_dir(&record).unwrap();
    let reply = call(&first, &request);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    drop(first);
    let first = open(host);
    let placement = || -> serde_json::Value {
        serde_json::from_slice(&fs::read(first.directory(&job.id).join("placement.json")).unwrap())
            .unwrap()
    };
    assert_eq!(placement()["lent"], true);
    let calls = fake.calls();
    assert!(call(&first, &request).error.is_none());
    let mut late = request.clone();
    late["placement_move"]["cpus"] = serde_json::json!([8]);
    assert!(call(&first, &late).error.unwrap().contains("conflict"));
    late["placement_move"]["generation"] = serde_json::json!(1);
    assert!(call(&first, &late).error.unwrap().contains("stale"));
    assert_eq!(
        fake.calls(),
        calls,
        "duplicate or stale move reached Docker"
    );
    for (id, expected) in [(&*first_id, "8,9"), (sidecar, "8,9"), (&*second_id, "0")] {
        let value: serde_json::Value =
            serde_json::from_str(&fake.docker(&["inspect", id]).text()).unwrap();
        assert_eq!(value[0]["HostConfig"]["CpusetCpus"], expected);
    }
    // The engine loses a sidecar after inspection but before its update.
    let side_id: serde_json::Value =
        serde_json::from_str(&fake.docker(&["inspect", sidecar]).text()).unwrap();
    let side_id = side_id[0]["Id"].as_str().unwrap().to_string();
    fake.on_call(move |engine, op| {
        if op.starts_with("update_cpuset ") && op.ends_with(" 7") {
            return Some(Err(std::io::Error::other("update failed")));
        }
        if op.starts_with(&format!("update_cpuset {side_id} ")) {
            engine.docker(&["rm", "--force", &side_id]);
        }
        None
    });
    let mut reclaim = request.clone();
    reclaim["placement_move"] =
        serde_json::json!({"instance":first.instance(), "generation":3, "cpus":[0]});
    let reply = call(&first, &reclaim);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    assert_eq!(placement()["lent"], false);
    assert_eq!(fake.docker(&["inspect", sidecar]).code, 1);
    let main: serde_json::Value =
        serde_json::from_str(&fake.docker(&["inspect", &first_id]).text()).unwrap();
    assert_eq!(main[0]["HostConfig"]["CpusetCpus"], "0");
    assert_eq!(main[0]["State"]["Running"], true);
    // A failed update on a surviving container still fences later requests.
    let mut next = reclaim;
    next["placement_move"]["generation"] = serde_json::json!(4);
    next["placement_move"]["cpus"] = serde_json::json!([7]);
    assert!(call(&first, &next).error.unwrap().contains("docker update"));
    next["placement_move"]["generation"] = serde_json::json!(5);
    let calls = fake.calls();
    let reply = call(&first, &next);
    assert!(!reply.safe_to_release);
    assert!(reply.error.unwrap().contains("update outcome is unknown"));
    assert_eq!(fake.calls(), calls);

    for runner in [&first, &second] {
        let reply = respond_to(
            &root.join(&runner.config().host),
            runner,
            &RunnerRequest::new("runner-cancel", &job.id),
        );
        assert!(reply.error.is_none(), "{:?}", reply.error);
    }
}

#[test]
fn startup_maintenance_waits_out_a_docker_fault_and_stops_when_told_to() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        wrq_runner::Runner::open(root.path().join("attempts"), Default::default()).unwrap();
    // A stop requested before the first attempt ends the wait without asking Docker anything.
    let mut retry = crate::docker_retry::DockerRetry::default();
    crate::runner_service::maintain_until_ready(&runner, &mut retry, &AtomicBool::new(true))
        .unwrap();
    // The first Docker call fails once; the wait goes on after the back-off and then succeeds.
    let marker = root.path().join("failed-once");
    let hook_marker = marker.clone();
    fake.on_call(move |_engine, _op| {
        if !hook_marker.exists() {
            let _ = fs::write(&hook_marker, "");
            return Some(Err(std::io::Error::other("daemon unavailable")));
        }
        None
    });
    crate::runner_service::maintain_until_ready(&runner, &mut retry, &AtomicBool::new(false))
        .unwrap();
    assert!(
        marker.exists(),
        "the first Docker call failed and was retried"
    );
}

#[test]
fn stopping_the_service_waits_for_its_threads_and_only_logs_a_docker_fault() {
    use std::thread;
    let docker_fault = || -> anyhow::Result<bool> {
        Err(wrq_runner::Error::Docker("daemon unavailable".into()).into())
    };
    let join = |upkeep| crate::runner_service::join_service(Default::default(), upkeep);
    join(None).unwrap();
    join(Some(thread::spawn(|| Ok(true)))).unwrap();
    join(Some(thread::spawn(docker_fault))).unwrap();
    let other = join(Some(thread::spawn(|| {
        Err(anyhow::anyhow!("state is corrupt"))
    })));
    assert!(format!("{:#}", other.unwrap_err()).contains("state is corrupt"));
    let panicked = join(Some(thread::spawn(|| -> anyhow::Result<bool> {
        panic!("maintenance fell over")
    })));
    assert!(format!("{:#}", panicked.unwrap_err()).contains("maintenance panicked"));
}

#[test]
fn runner_info_keeps_host_telemetry_when_volume_inventory_fails() {
    let fake = wrq_runner::MockEngine::install();
    fake.on_call(|_engine, op| {
        if op == "list_volumes" {
            return Some(Err(std::io::Error::other("/volumes timed out")));
        }
        None
    });
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut config = wrq_runner::RunnerConfig::default();
    config.host = "pve2".into();
    let runner = wrq_runner::Runner::open(root.path().join("attempts"), config).unwrap();
    let request = crate::runner_transport::RunnerRequest::new("runner-info", "");
    let mut reply = crate::runner_transport::RunnerReply::default();
    crate::runner_service::answer_runner_info(&runner, &request, &mut reply).unwrap();
    assert!(reply.volumes.is_empty());
    assert!(reply
        .volumes_error
        .as_deref()
        .unwrap_or("")
        .contains("/volumes timed out"));
    assert_eq!(reply.host.as_deref(), Some("pve2"));
    assert!(reply.disk.iter().any(|space| space.total_bytes > 0));
    assert!(reply.retention_policy.is_some());
    assert!(reply.model_dispatch_fence);
}

#[test]
fn runner_socket_accepts_concurrent_burst_without_tick_delay() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner_root = root.path().to_path_buf();
    let config = wrq_runner::RunnerConfig {
        host: "pve1".into(),
        ..Default::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread_root = runner_root.clone();
    let task = std::thread::spawn(move || {
        crate::runner_service::serve_inner(
            &thread_root,
            config,
            ArchiveLimits::default(),
            &thread_stop,
            Duration::from_secs(3600),
        )
        .unwrap();
    });
    wait_for("the runner service up", || {
        let ready =
            crate::Startup::read(&runner_root).is_some_and(|status| status.step == "service up");
        if ready && runner_root.join("runner.sock").exists() {
            Ok(())
        } else {
            Err("runner not ready".to_owned())
        }
    });
    let burst = 20_usize;
    let barrier = Arc::new(std::sync::Barrier::new(burst));
    let started = std::time::Instant::now();
    let handles: Vec<_> = (0..burst)
        .map(|_| {
            let root = runner_root.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let request = RunnerRequest::new(crate::runner_transport::CPU_LOAD, "");
                let body = serde_json::to_vec(&request).unwrap();
                barrier.wait();
                let mut out = Vec::new();
                crate::proxy(&root, &request.verb, Cursor::new(body), &mut out).unwrap();
                let reply =
                    serde_json::from_slice::<crate::runner_transport::RunnerReply>(&out).unwrap();
                assert_eq!(reply.host.as_deref(), Some("pve1"));
                assert!(reply.error.is_none(), "{:?}", reply.error);
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    let elapsed = started.elapsed();
    // 20 concurrent requests would take >= 2 s at 1 accept per 100 ms tick.
    assert!(
        elapsed < Duration::from_secs(1),
        "burst of {burst} requests took {elapsed:?}"
    );
    stop.store(true, Ordering::Relaxed);
    task.join().unwrap();
}

#[test]
fn runner_info_records_coordinator_sweep_build_keys() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_runner::RunnerConfig {
        host: "pve2".into(),
        ..Default::default()
    };
    let runner = wrq_runner::Runner::open(root.path().join("attempts"), config).unwrap();
    let mut request = RunnerRequest::new("runner-info", "");
    request.sweep_build_keys = Some(["build-key-1".into()].into());
    let mut reply = crate::runner_transport::RunnerReply::default();
    crate::runner_service::answer_runner_info(&runner, &request, &mut reply).unwrap();
    let recorded = runner
        .remote_sweep_keys(Duration::from_secs(60))
        .lock()
        .unwrap()
        .clone();
    assert_eq!(recorded, Some(["build-key-1".into()].into()));

    // Legacy wire payload omitting `sweep_build_keys` deserializes to None and clears keys.
    let wire = serde_json::to_value(RunnerRequest::new("runner-info", "")).unwrap();
    assert!(!wire.as_object().unwrap().contains_key("sweep_build_keys"));
    let legacy: RunnerRequest = serde_json::from_value(wire).unwrap();
    assert_eq!(legacy.sweep_build_keys, None);
    let mut legacy_reply = crate::runner_transport::RunnerReply::default();
    crate::runner_service::answer_runner_info(&runner, &legacy, &mut legacy_reply).unwrap();
    assert_eq!(
        *runner
            .remote_sweep_keys(Duration::from_secs(60))
            .lock()
            .unwrap(),
        None
    );
}

#[test]
fn runner_cancel_with_missing_record_cleans_up_orphaned_containers_and_proves_safe_to_release() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        wrq_runner::Runner::open(root.path().join("attempts"), Default::default()).unwrap();
    let id = "orphaned-cancel-job";
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "orphaned-sidecar",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={}", runner.instance()),
            "--label",
            &format!("wrq.host={}", runner.config().host),
            "--label",
            &format!("wrq.job={id}"),
            "alpine:3.20",
        ])
        .code,
        0
    );

    // Read-only poll must NOT remove the container and must NOT report safe_to_release.
    let poll = respond_to(root.path(), &runner, &RunnerRequest::new("runner-poll", id));
    assert!(poll.error.is_some());
    assert!(!poll.safe_to_release);
    assert_eq!(fake.docker(&["inspect", "orphaned-sidecar"]).code, 0);

    // runner-cancel with missing attempt record tears down the orphaned container and sets
    // safe_to_release = true so the manager can settle the job instead of livelocking.
    let cancel = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-cancel", id),
    );
    assert!(cancel.error.is_some());
    assert!(cancel.safe_to_release);
    assert_ne!(fake.docker(&["inspect", "orphaned-sidecar"]).code, 0);

    // Corrupt attempt record (non-NotFound) fails closed and never triggers recordless teardown.
    let corrupt_id = "corrupt-cancel-job";
    let _ = wrq_runner::SqliteAttemptDb::open(&root.path().join("attempts")).unwrap();
    let conn = rusqlite::Connection::open(root.path().join("attempts/attempts.sqlite")).unwrap();
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, record) VALUES (?1, 'Running', 0, 0, 0, 1, '{not-json')",
        [corrupt_id],
    )
    .unwrap();
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "corrupt-sidecar",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={}", runner.instance()),
            "--label",
            &format!("wrq.host={}", runner.config().host),
            "--label",
            &format!("wrq.job={corrupt_id}"),
            "alpine:3.20",
        ])
        .code,
        0
    );
    let corrupt_cancel = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-cancel", corrupt_id),
    );
    assert!(corrupt_cancel.error.is_some());
    assert!(!corrupt_cancel.safe_to_release);
    assert_eq!(fake.docker(&["inspect", "corrupt-sidecar"]).code, 0);

    // Corrupt DB record with zero containers still fails closed on runner-cancel.
    let dir_corrupt_id = "dir-corrupt-cancel-job";
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, record) VALUES (?1, 'Running', 0, 0, 0, 1, '{not-json')",
        [dir_corrupt_id],
    )
    .unwrap();
    let dir_corrupt = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-cancel", dir_corrupt_id),
    );
    assert!(dir_corrupt.error.is_some());
    assert!(!dir_corrupt.safe_to_release);

    // Transient teardown error on missing-record cancel keeps safe_to_release = false until retry.
    let retry_id = "retry-cancel-job";
    assert_eq!(
        fake.docker(&[
            "volume",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={}", runner.instance()),
            "--label",
            &format!("wrq.host={}", runner.config().host),
            "--label",
            &format!("wrq.job={retry_id}"),
            "retry-busy-vol",
        ])
        .code,
        0
    );
    fake.on_call(|_engine, op| {
        if op.starts_with("remove_volume retry-busy-vol") {
            return Some(Err(std::io::Error::other(
                "Error response from daemon: remove retry-busy-vol: volume is in use - [c1]",
            )));
        }
        None
    });
    let deferred = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-cancel", retry_id),
    );
    assert!(deferred.error.is_some());
    assert!(!deferred.safe_to_release);
    fake.clear_hook();
    let settled = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-cancel", retry_id),
    );
    assert!(settled.error.is_some());
    assert!(settled.safe_to_release);
}
