#[test]
fn runner_placement_rejects_numeric_times() {
    let request = serde_json::to_value(RunnerRequest::new("runner-placement-launch", "job")).unwrap();
    for field in ["placement_prepare_until", "start_confirm_deadline", "start_confirm_window"] {
        let mut invalid = request.clone();
        invalid[field] = 60.into();
        assert!(serde_json::from_value::<RunnerRequest>(invalid).is_err(), "{field}");
    }
    let mut invalid = request;
    invalid["placement_grant"] = serde_json::json!({"instance": "runner", "deadline_ms": 1500});
    assert!(serde_json::from_value::<RunnerRequest>(invalid).is_err());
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
    std::io::Write::write_fmt(&mut &wrong, format_args!("{}\n/wrong", runner.instance())).unwrap();
    wrong.try_lock().unwrap();
    assert!(advert(&runner).get("placement_lease").is_none());
    drop(wrong);
    fs::write(expiry.join("runner-id"), runner.instance()).unwrap();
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
        "placement_grant": {"instance": instance, "deadline": wire_time(deadline)}})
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
    offer["placement_prepare_until"] = wire_time(first + 60_000).into();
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
        offer["start_confirm_window"] = "1m".into();
        offer["start_confirmation_instance"] = runner.instance().into();
    }
    let prepared = placement_wire_call(&root, &runner, prepare, offer.clone());
    assert_eq!(prepared["placement_prepared"], true, "{prepared}");
    assert!(prepared["placement_deadline"].is_null(), "{prepared}");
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
    invalid["start_confirm_deadline"] = wire_time(1).into();
    let refused = placement_wire_call(&root, &runner, launch, invalid);
    assert!(refused["error"]
        .as_str()
        .unwrap()
        .contains("placement prepare"));
    let reply = placement_wire_call(&root, &runner, launch, request(first));
    assert_eq!(reply["placement_deadline"], wire_time(first), "{reply}");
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
    assert_eq!(renew(&runner, newer)["placement_deadline"], wire_time(newer));
    assert_eq!(renew(&runner, first)["placement_deadline"], wire_time(newer));
    let attempt = runner.attempt(&id).unwrap();
    let stop_deadline =
        crate::pool_placement_lease::timeout_stop_deadline(attempt.started_ms + attempt.timeout_ms);
    assert!(renew(&runner, stop_deadline + 1)["error"]
        .as_str()
        .unwrap()
        .contains("timeout"));
    assert_eq!(
        renew(&runner, stop_deadline)["placement_deadline"],
        wire_time(stop_deadline)
    );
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
        let stale = placement_wire_call(&root, &restarted, launch, request(stop_deadline));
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
    assert_eq!(poll["placement_deadline"], wire_time(stop_deadline), "{poll}");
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
        page["attempt"].is_null() && page["placement_stopped_at"].is_null(),
        "{page}"
    );
    let settled = placement_wire_call(
        &root,
        &restarted,
        "runner-poll",
        serde_json::json!({"id": id}),
    );
    assert_eq!(settled["attempt"]["outcome"], "Cancelled", "{settled}");
    assert!(settled["placement_stopped_at"].as_str().is_some(), "{settled}");
}
