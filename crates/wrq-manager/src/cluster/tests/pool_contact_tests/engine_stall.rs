// r[verify cluster.host-answer]
#[test]
fn stalled_engine_replies_do_not_count_as_host_answers() {
    let responsive_reply = RunnerReply {
        host: Some("host1".into()),
        ..RunnerReply::default()
    };
    let stalled_reply = RunnerReply {
        host: Some("host1".into()),
        engine_stalled_secs: Some(30),
        ..RunnerReply::default()
    };
    assert!(crate::pool_contact::replied("host1", &Ok(responsive_reply)));
    assert!(!crate::pool_contact::replied("host1", &Ok(stalled_reply)));

    let responsive_fault: anyhow::Error = crate::runner_transport::RunnerFault {
        message: "busy".into(),
        safe_to_release: false,
        start_refused: false,
        host: Some("host1".into()),
        instance: None,
        engine_stalled_secs: None,
    }
    .into();
    let stalled_fault: anyhow::Error = crate::runner_transport::RunnerFault {
        message: "container engine polling stalled for 30 s".into(),
        safe_to_release: false,
        start_refused: false,
        host: Some("host1".into()),
        instance: None,
        engine_stalled_secs: Some(30),
    }
    .into();
    assert!(crate::pool_contact::replied("host1", &Err(responsive_fault)));
    assert!(!crate::pool_contact::replied("host1", &Err(stalled_fault)));

    // Exercise note_engine_stall on a runner whose container listing fails past engine_stall_after.
    let fake = wrq_runner::MockEngine::install();
    fake.on_call(|_, op| {
        op.starts_with("list_containers")
            .then(|| Err(std::io::Error::other("frozen")))
    });
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut cfg = wrq_runner::RunnerConfig::default();
    cfg.engine_stall_after = std::time::Duration::from_millis(1);
    let runner = wrq_runner::Runner::open(dir.path().to_owned(), cfg).unwrap();
    runner.sample_stats();
    wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(5));
    let mut info_reply = RunnerReply::default();
    crate::runner_service::note_engine_stall(&runner, true, &mut info_reply);
    assert!(info_reply.engine_stalled_secs.is_some());
    assert!(info_reply
        .error
        .as_deref()
        .is_some_and(|msg| msg.contains("container engine polling stalled")));
    let mut retain_reply = RunnerReply::default();
    crate::runner_service::note_engine_stall(&runner, false, &mut retain_reply);
    assert!(retain_reply.engine_stalled_secs.is_some());
    assert!(retain_reply.error.is_none());

    // Exercise fetch_logs / logs_checked: stalled runner returns logs without recording host answer.
    struct StalledLogRemote {
        stalled: Option<u64>,
    }
    impl crate::runner_transport::RunnerClient for StalledLogRemote {
        fn call(
            &self,
            _request: &crate::runner_transport::RunnerRequest,
        ) -> anyhow::Result<RunnerReply> {
            Ok(RunnerReply {
                host: Some("0".into()),
                engine_stalled_secs: self.stalled,
                logs: Vec::new(),
                cursor: 1,
                ..RunnerReply::default()
            })
        }
    }
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("log-job"));
    rig.step(0);
    let job = rig.job("log-job").clone();
    let mut remotes: crate::runner_transport::Runners = std::collections::BTreeMap::new();
    remotes.insert(
        "0".into(),
        std::sync::Arc::new(StalledLogRemote { stalled: Some(45) }),
    );
    let replied = std::cell::RefCell::new(Vec::new());
    let page = crate::pool_service::fetch_logs(&remotes, &job, 0, &replied).unwrap();
    assert_eq!(page.cursor, 1);
    assert!(replied.borrow().is_empty());
    remotes.insert(
        "0".into(),
        std::sync::Arc::new(StalledLogRemote { stalled: None }),
    );
    let page = crate::pool_service::fetch_logs(&remotes, &job, 0, &replied).unwrap();
    assert_eq!(page.cursor, 1);
    assert_eq!(replied.borrow().as_slice(), ["0"]);

    // Exercise settle_retired_placement: stalled runner releases placement without answering host.
    rig.coordinator.contact_tick(30_000).unwrap();
    assert_eq!(
        rig.pool().host_state("0"),
        Some(HostState::Silent { since: wrq_core::UnixMillis::from_millis(30_000) })
    );
    rig.coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .retired_placements
        .insert(
            "ret-1".into(),
            wrq_core::RetiredPlacement {
                host: "0".into(),
                instance: "inst-0".into(),
                deadline_ms: 999_999,
            },
        );
    let cleaned_stalled = RunnerReply {
        host: Some("0".into()),
        instance: Some("inst-0".into()),
        placement_cleaned: true,
        engine_stalled_secs: Some(45),
        ..RunnerReply::default()
    };
    crate::pool_service::settle_retired_placement(
        &mut rig.coordinator,
        "ret-1",
        Ok(cleaned_stalled),
        31_000,
    )
    .unwrap();
    assert!(!rig.pool().has_retired_placement("0"));
    assert_eq!(
        rig.pool().host_state("0"),
        Some(HostState::Silent { since: wrq_core::UnixMillis::from_millis(30_000) })
    );
}

#[test]
fn started_host_lost_job_releases_hold_when_runner_loses_attempt_record() {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("started-lost"));
    rig.step(1);
    assert_eq!(rig.job("started-lost").phase, Phase::Running);
    assert!(rig.job("started-lost").attempt.is_some());

    rig.silence("0");
    rig.step(631_000);
    assert_eq!(rig.job("started-lost").phase, Phase::Ended);
    assert!(rig.job("started-lost").host_lost_cpu_hold);
    assert!(!rig.pool().hosts["0"].ledger.running().is_empty());

    // A wrong-instance fault for a bound model job must NOT escalate cleaning_up.
    rig.coordinator
        .state
        .jobs
        .get_mut("started-lost")
        .unwrap()
        .model_dispatch_instance = Some("owner".into());
    let wrong_instance_fault = RunnerReply {
        host: Some("0".into()),
        instance: Some("replacement".into()),
        error: Some("read attempt state: No such file or directory".into()),
        safe_to_release: false,
        ..Default::default()
    };
    crate::pool_service::settle_task(
        &mut rig.coordinator,
        "started-lost",
        crate::runner_transport::runner_result("runner-recover", wrong_instance_fault),
        631_000,
    )
    .unwrap();
    assert!(!rig.job("started-lost").cleaning_up);
    rig.coordinator
        .state
        .jobs
        .get_mut("started-lost")
        .unwrap()
        .model_dispatch_instance = None;

    // First runner-recover fails with safe_to_release = false (surviving containers, missing record):
    // manager escalates to runner-cancel on the next tick.
    let unsafe_fault = RunnerReply {
        host: Some("0".into()),
        error: Some("read attempt state: No such file or directory".into()),
        safe_to_release: false,
        ..Default::default()
    };
    crate::pool_service::settle_task(
        &mut rig.coordinator,
        "started-lost",
        crate::runner_transport::runner_result("runner-recover", unsafe_fault),
        631_001,
    )
    .unwrap();
    assert!(rig.job("started-lost").host_lost_cpu_hold);
    assert!(rig.job("started-lost").cleaning_up);

    // Step dispatch_observations while cleaning_up == true and verify it dispatches runner-cancel.
    let cancel_dispatched = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_flag = Arc::clone(&cancel_dispatched);
    rig.remotes.insert(
        "0".into(),
        Arc::new(Scripted(Box::new(move |request| {
            if request.verb == "runner-cancel" {
                cancel_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                return crate::runner_transport::runner_result(
                    "runner-cancel",
                    RunnerReply {
                        host: Some("0".into()),
                        error: Some("read attempt state: No such file or directory".into()),
                        safe_to_release: true,
                        ..Default::default()
                    },
                );
            }
            Ok(RunnerReply {
                host: Some("0".into()),
                ..Default::default()
            })
        }))),
    );
    rig.step(631_002);
    assert!(cancel_dispatched.load(std::sync::atomic::Ordering::SeqCst));
    assert!(!rig.job("started-lost").host_lost_cpu_hold);
    assert!(!rig.job("started-lost").cleaning_up);
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
}
