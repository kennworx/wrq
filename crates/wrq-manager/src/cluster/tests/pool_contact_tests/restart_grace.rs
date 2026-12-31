// r[verify cluster.host-grace]
#[test]
fn first_startup_list_reports_renewed_lost_contact_grace() {
    let platforms = ["linux/amd64"];
    let mut rig = Rig::new(&platforms);
    rig.submit(container("restart-contact"));
    rig.step(0);
    rig.coordinator.contact_tick(150_000).unwrap();
    assert_eq!(rig.job("restart-contact").grace_left_secs, Some(480));
    rig.silence("0");
    let Rig {
        coordinator,
        remotes,
        root,
        ..
    } = rig;
    drop(coordinator);
    let http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "0").unwrap();
    let list = http.client_list_context();
    let before = crate::service::now();
    // Skip the service loop so only the initial snapshot can be read.
    crate::pool_service::serve_inner(
        root.path(),
        crate::pool_config_tests::pool(&platforms),
        120_000,
        crate::ArchiveLimits::default(),
        &AtomicBool::new(true),
        Some(http),
        &remotes,
        None,
    )
    .unwrap();
    let listing = list
        .client_ls(&crate::Request::new("ls"), None, None)
        .unwrap();
    let [job] = listing.jobs.as_slice() else {
        panic!("expected one job");
    };
    assert_eq!(job.id, "restart-contact");
    assert_eq!(job.grace_left_secs, Some(600));
    let wrq_api::types::ClientContact::ClientContactLost(contact) = &job.contact else {
        panic!("expected lost contact, got {:?}", job.contact);
    };
    let since = wrq_core::UnixMillis::from_utc_text(&contact.lost_contact.since).unwrap();
    assert!((before..=crate::service::now()).contains(&since.as_millis()));
}

#[test]
fn restart_renews_lost_contact_grace_with_an_early_tick() {
    restart_during_lost_contact(629_999, false);
}

#[test]
fn restart_renews_lost_contact_grace_with_a_tick_at_silence() {
    restart_during_lost_contact(630_000, false);
}

#[test]
fn restarted_grace_can_expire_on_the_first_tick() {
    restart_during_lost_contact(1_200_000, false);
}

#[test]
fn an_answer_clears_lost_contact_during_restart_grace() {
    restart_during_lost_contact(629_999, true);
}

fn restart_during_lost_contact(first_tick: u64, answers: bool) {
    const DEADLINE: u64 = 1_200_000;
    let mut rig = Rig::new(&["linux/amd64"]);
    let id = "restart-contact";
    rig.submit(container(id));
    rig.step(0);
    rig.coordinator.contact_tick(150_000).unwrap();
    let lost = JobContact::LostContact { since_ms: 30_000 };
    assert_eq!(rig.job(id).contact, lost);

    let root = rig.root.path();
    let mut reopened = Manager::open_pool(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    reopened.start_contact_clocks(600_000);
    let renewed = JobContact::LostContact { since_ms: 600_000 };
    assert_eq!(reopened.state.jobs[id].phase, Phase::Running);
    assert_eq!(reopened.state.jobs[id].contact, renewed);
    assert_eq!(reopened.state.jobs[id].grace_left_secs, Some(600));

    if first_tick < DEADLINE {
        reopened.contact_tick(first_tick).unwrap();
        assert!(!reopened.state.pool.as_ref().unwrap().hosts["0"].available);
        assert_eq!(reopened.state.jobs[id].phase, Phase::Running);
        assert_eq!(reopened.state.jobs[id].contact, renewed);
        assert_eq!(
            reopened.state.jobs[id].grace_left_secs,
            Some((DEADLINE - first_tick) / 1000)
        );
        if answers {
            reopened.host_answered("0", first_tick);
            assert!(reopened.state.pool.as_ref().unwrap().hosts["0"].available);
            assert_eq!(reopened.state.jobs[id].contact, JobContact::Running);
            assert_eq!(reopened.state.jobs[id].grace_left_secs, None);
            return;
        }
        reopened.contact_tick(DEADLINE - 1).unwrap();
        assert_eq!(reopened.state.jobs[id].contact, renewed);
    }
    reopened.contact_tick(DEADLINE).unwrap();
    assert!(reopened.ended_host_lost(id));
    reopened.host_answered("0", DEADLINE + 1);
    assert_eq!(reopened.state.jobs[id].phase, Phase::Ended);
    assert_eq!(reopened.state.jobs[id].ended_ms, Some(DEADLINE));
}

// r[verify cluster.host-contact]
#[test]
fn a_returning_host_settles_a_job_that_kept_running() {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("job-1"));
    rig.step(0);
    rig.silence("0");
    rig.step(31_000);
    rig.step(151_000);
    assert_eq!(
        rig.pool().host_state("0").map(HostState::name),
        Some("down")
    );
    assert!(matches!(
        rig.job("job-1").contact,
        JobContact::LostContact { .. }
    ));
    rig.answer("0");
    rig.step(200_000);
    let job = rig.job("job-1");
    assert_eq!(job.contact, JobContact::Running);
    assert_eq!(job.grace_left_secs, None);
    assert_eq!(
        job.phase,
        Phase::Running,
        "a job that kept running is not killed"
    );
    assert_eq!(job.outcome, None);
    assert!(rig.pool().hosts["0"].available);
    assert!(!rig.called("0 runner-cancel"));
    // Its containers and files then show how it really ended.
    rig.ended.lock().unwrap().insert("job-1".into());
    rig.step(201_000);
    rig.step(202_000);
    assert_eq!(rig.job("job-1").phase, Phase::Ended);
    assert_eq!(rig.job("job-1").outcome, Some(Outcome::Passed));
}

#[test]
fn a_pinned_tla_run_waits_for_its_host() {
    a_pinned_run_waits_for_its_host(crate::manager_tests::tla_submission());
}

#[test]
fn a_pinned_quint_run_waits_for_its_host() {
    a_pinned_run_waits_for_its_host(crate::manager_tests::quint_submission());
}

fn a_pinned_run_waits_for_its_host(tla: crate::Submission) {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    let id = tla.id.clone();
    rig.submit(tla.clone());
    rig.step(0);
    assert_eq!(rig.job(&id).host.as_deref(), Some("0"));
    // The run failed with a fault; submitting it again pins the new attempt to host 0.
    let job = rig.coordinator.state.jobs.get_mut(&id).unwrap();
    job.phase = Phase::Ended;
    job.outcome = Some(Outcome::Error("runner fault".into()));
    rig.coordinator.state.finish(&JobId::new(&id));
    rig.submit(tla);
    assert_eq!(rig.job(&id).host.as_deref(), Some("0"));
    assert_eq!(rig.job(&id).phase, Phase::Queued);
    rig.silence("0");
    rig.step(31_000);
    rig.step(151_000);
    assert_eq!(
        rig.pool().host_state("0").map(HostState::name),
        Some("down")
    );
    rig.step(152_000);
    assert_eq!(
        rig.job(&id).phase,
        Phase::Queued,
        "host 1 is free, but the run is pinned"
    );
    let Some(wrq_core::Outlook::Waits(reason)) = rig.pool().outlook(&JobId::new(&id)) else {
        panic!("expected the pinned run to wait");
    };
    assert!(reason.contains("pinned to 0"), "{reason}");
    rig.answer("0");
    rig.step(200_000);
    rig.step(201_000);
    assert_eq!(rig.job(&id).host.as_deref(), Some("0"));
    assert_eq!(rig.job(&id).phase, Phase::Running);
}
