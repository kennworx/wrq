#[test]
fn unchanged_control_decisions_do_not_save() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    let check = |coordinator: &mut Manager<SqliteStore>, request: &Request, now| {
        coordinator.store.line(None);
        let reply = coordinator.handle(request, now);
        if request.verb == "resume" {
            assert!(reply.is_err());
        } else {
            reply.unwrap();
        }
        assert_eq!(
            coordinator.store.line(None),
            "saves=0 bytes=na state_json_bytes=0 by=none",
            "{}",
            request.verb
        );
    };
    let hold = control("hold", &id);
    coordinator.handle(&hold, 1).unwrap();
    check(&mut coordinator, &hold, 2);
    let release = control("release", &id);
    coordinator.handle(&release, 3).unwrap();
    check(&mut coordinator, &release, 4);
    let mut priority = control("priority", &id);
    priority.priority = Some(42);
    coordinator.handle(&priority, 5).unwrap();
    check(&mut coordinator, &priority, 6);
    let queue_hold = Request::new("queue-hold");
    coordinator.handle(&queue_hold, 7).unwrap();
    check(&mut coordinator, &queue_hold, 8);
    let queue_release = Request::new("queue-release");
    coordinator.handle(&queue_release, 9).unwrap();
    check(&mut coordinator, &queue_release, 10);
    run(&mut coordinator, &id);
    let pause = control("pause", &id);
    coordinator.handle(&pause, 11).unwrap();
    check(&mut coordinator, &pause, 12);
    check(&mut coordinator, &control("resume", &id), 13);
    let freeze = control("freeze", &id);
    coordinator.handle(&freeze, 14).unwrap();
    check(&mut coordinator, &freeze, 15);
    coordinator.state.jobs.get_mut(&id).unwrap().phase = Phase::Ended;
    coordinator.state.jobs.get_mut(&id).unwrap().held = None;
    check(&mut coordinator, &control("cancel", &id), 16);
}

#[test]
fn client_cancel_and_priority_contract_matches_exec() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let mut submit = Request::new("submit");
    submit.submission = Some(submission());
    coordinator.handle(&submit, 0).unwrap();

    let mut priority = control("priority", "job-1");
    priority.priority = Some(7);
    let cancel = control("cancel", "job-1");
    for request in [priority, cancel] {
        let json = serde_json::to_value(&request).unwrap();
        if request.verb == "priority" {
            serde_json::from_value::<wrq_api::types::ClientCancelRequest>(json.clone())
                .unwrap_err();
        } else {
            serde_json::from_value::<wrq_api::types::ClientPriorityRequest>(json.clone())
                .unwrap_err();
        }
        let http = if request.verb == "priority" {
            let generated: wrq_api::types::ClientPriorityRequest =
                serde_json::from_value(json.clone()).unwrap();
            wrq_api::client::wrq::client_priority::request(
                "http://localhost",
                &wrq_api::client::wrq::client_priority::Request { body: generated },
            )
            .unwrap()
        } else {
            let generated: wrq_api::types::ClientCancelRequest =
                serde_json::from_value(json.clone()).unwrap();
            wrq_api::client::wrq::client_cancel::request(
                "http://localhost",
                &wrq_api::client::wrq::client_cancel::Request { body: generated },
            )
            .unwrap()
        };
        assert_eq!(http.method().as_str(), "POST");
        assert_eq!(
            http.uri().path(),
            format!("/api/v1/client/{}", request.verb)
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(http.body()).unwrap(),
            json
        );
        let response = coordinator.handle(&request, 2).unwrap();
        let json = serde_json::to_value(response).unwrap();
        let generated: wrq_api::types::ClientStatus = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(generated).unwrap(), json);
    }
    let mut second = submission();
    second.id = "job-2".into();
    let mut submit = Request::new("submit");
    submit.submission = Some(second);
    coordinator.handle(&submit, 3).unwrap();
    let mut cancel = Request::new("cancel");
    cancel.worktree = Some("/a".into());
    let json = serde_json::to_value(&cancel).unwrap();
    let generated: wrq_api::types::ClientCancelRequest =
        serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(generated).unwrap(), json);
    let response = coordinator.handle(&cancel, 4).unwrap();
    assert_eq!(response.jobs[0].id, "job-2");
    let json = serde_json::to_value(response).unwrap();
    let generated: wrq_api::types::ClientStatus = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(generated).unwrap(), json);
}

macro_rules! client_control_parity {
    ($test:ident, $verb:literal, $request_type:ty, $setup:expr) => {
        #[test]
        fn $test() {
            let dir = tempfile::tempdir_in("../../tmp").unwrap();
            let mut coordinator = open(dir.path());
            let id = queued(&mut coordinator);
            let mut request = control($verb, &id);
            ($setup)(&mut coordinator, &id, &dir, &mut request);
            let json = serde_json::to_value(&request).unwrap();
            let generated: $request_type = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(serde_json::to_value(generated).unwrap(), json);
            let response = coordinator.handle(&request, 10).unwrap();
            let json = serde_json::to_value(response).unwrap();
            let generated: wrq_api::types::ClientStatus =
                serde_json::from_value(json.clone()).unwrap();
            assert_eq!(serde_json::to_value(generated).unwrap(), json);
        }
    };
}

client_control_parity!(
    client_hold_parity,
    "hold",
    wrq_api::types::ClientHoldRequest,
    |_: &mut Manager<SqliteStore>, _: &str, _: &tempfile::TempDir, request: &mut Request| {
        request.reason = Some("maintenance".into());
    }
);
client_control_parity!(
    client_release_parity,
    "release",
    wrq_api::types::ClientReleaseRequest,
    |coordinator: &mut Manager<SqliteStore>, id: &str, _: &tempfile::TempDir, _: &mut Request| {
        coordinator.handle(&control("hold", id), 1).unwrap();
    }
);
client_control_parity!(
    client_pause_parity,
    "pause",
    wrq_api::types::ClientPauseRequest,
    |coordinator: &mut Manager<SqliteStore>, id: &str, _: &tempfile::TempDir, _: &mut Request| {
        run(coordinator, id);
    }
);
client_control_parity!(
    client_freeze_parity,
    "freeze",
    wrq_api::types::ClientFreezeRequest,
    |coordinator: &mut Manager<SqliteStore>, id: &str, _: &tempfile::TempDir, _: &mut Request| {
        run(coordinator, id);
    }
);
client_control_parity!(
    client_unfreeze_parity,
    "unfreeze",
    wrq_api::types::ClientUnfreezeRequest,
    |coordinator: &mut Manager<SqliteStore>, id: &str, _: &tempfile::TempDir, _: &mut Request| {
        run(coordinator, id);
        coordinator.handle(&control("freeze", id), 1).unwrap();
    }
);
client_control_parity!(
    client_resume_parity,
    "resume",
    wrq_api::types::ClientResumeRequest,
    |coordinator: &mut Manager<SqliteStore>,
     id: &str,
     dir: &tempfile::TempDir,
     request: &mut Request| {
        coordinator.state.ledger.withdraw(&JobId::new(id));
        std::fs::create_dir_all(dir.path().join("attempts/checkpoints").join(id)).unwrap();
        let job = coordinator.state.jobs.get_mut(id).unwrap();
        job.phase = Phase::Paused;
        job.checkpoint = Some(wrq_runner::Checkpoint {
            attempt: id.into(),
            recovery: wrq_runner::Recovery {
                cpus: 4,
                fingerprint: None,
            },
        });
        request.resume = Some(crate::Resume {
            size: Some(wrq_core::Size::Small),
            timeout_secs: Some(1800),
            memory_mib: Some(512),
        });
    }
);
