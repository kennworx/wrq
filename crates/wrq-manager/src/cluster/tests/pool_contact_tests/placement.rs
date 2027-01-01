// r[verify storage.startup-preflight]
#[test]
fn pool_rejects_legacy_storage_before_creating_the_other_database() {
    let stores = ["state.sqlite", "samples.sqlite", "attempts/attempts.sqlite"];
    for legacy in stores {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        std::fs::create_dir(root.path().join("attempts")).unwrap();
        rusqlite::Connection::open(root.path().join(legacy))
            .unwrap()
            .execute_batch("CREATE TABLE legacy (ts_ms INTEGER)")
            .unwrap();
        let error = crate::pool_service::serve_pool_with_options(
            root.path(),
            crate::pool_config_tests::pool(&["linux/amd64"]),
            120_000,
            crate::ArchiveLimits::default(),
            None,
            None,
            crate::ServiceShutdown::flag_only(&AtomicBool::new(true)),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("fresh"), "{error:#}");
        for absent in stores.into_iter().filter(|path| *path != legacy) {
            assert!(!root.path().join(absent).exists(), "{absent}");
        }
    }
}

// r[verify jobs.manager-recovery]
#[test]
fn pool_places_on_two_runners_and_survives_coordinator_restart() {
    let platforms = ["linux/amd64", "linux/amd64"];
    let mut rig = Rig::new(&platforms);
    for (id, now) in [("first", 1), ("second", 2)] {
        let mut submission = container(id);
        submission.job_file.push_str("\nplatforms=['linux/amd64']");
        rig.submit(submission);
        rig.step(now);
        assert_eq!(rig.job(id).phase, Phase::Running);
        assert!(rig.job(id).cpu_ids.is_empty());
        let admitted = rig.job(id).admitted.as_ref().unwrap();
        assert_eq!(admitted.pool_size, Some(1));
        assert!(rig.job(id).attempt.is_some());
    }
    let first = rig.job("first").host.clone().unwrap();
    let second = rig.job("second").host.clone().unwrap();
    assert_ne!(first, second);
    rig.coordinator.save_when_due(true, 3).unwrap();

    let Rig {
        coordinator,
        remotes,
        ended,
        verbs,
        root,
        ..
    } = rig;
    drop(coordinator);
    verbs.lock().unwrap().clear();
    // The second job ends while the coordinator is down; the first is still running.
    ended.lock().unwrap().insert("second".into());
    // Run real startup, then drain its in-flight calls on stop, without a periodic
    // poll that could mask missing startup recovery.
    crate::pool_service::serve_inner(
        root.path(),
        crate::pool_config_tests::pool(&platforms),
        120_000,
        crate::ArchiveLimits::default(),
        &AtomicBool::new(true),
        None,
        &remotes,
        None,
    )
    .unwrap();
    let mut calls = verbs.lock().unwrap().clone();
    calls.sort();
    let mut expected = [
        format!("{first} runner-recover"),
        format!("{second} runner-recover"),
    ];
    expected.sort();
    assert_eq!(
        calls, expected,
        "recover each attempt without another start"
    );
    use crate::Store as _;
    let saved = SqliteStore::open(&root.path().join("state.sqlite"))
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert_eq!(saved.jobs["first"].host.as_deref(), Some(first.as_str()));
    assert_eq!(saved.jobs["first"].phase, Phase::Running);
    assert_eq!(saved.jobs["second"].host.as_deref(), Some(second.as_str()));
    assert_eq!(saved.jobs["second"].outcome, Some(Outcome::Passed));
}

#[test]
fn pool_accept_exclusion_is_visible_in_status() {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    let mut pool = serde_json::to_value(rig.pool()).unwrap();
    pool["hosts"]["0"]["accept"] = serde_json::json!({"projects": ["other"]});
    pool["hosts"]["1"]["accept"] = serde_json::json!({"jobs": ["other"]});
    rig.coordinator.state.pool = Some(serde_json::from_value(pool).unwrap());
    rig.submit(container("job-1"));
    rig.step(1);
    let reply = rig
        .coordinator
        .handle(&crate::Request::new("status"), 1)
        .unwrap();
    assert_eq!(reply.jobs[0].phase, Phase::Queued);
    assert_eq!(
        reply.jobs[0]
            .progress
            .as_ref()
            .unwrap()
            .waiting_for
            .as_deref(),
        Some("not accepted by accept.projects on 0; not accepted by accept.jobs on 1")
    );
    rig.coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("1")
        .unwrap()
        .accept = None;
    rig.step(2);
    assert_eq!(rig.job("job-1").host.as_deref(), Some("1"));
}

#[test]
fn restored_repository_refusal_names_only_an_established_legacy_forge() {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("job-1"));
    let state = &mut rig.coordinator.state;
    state.jobs.get_mut("job-1").unwrap().forgejo = Some(crate::http_tests::forgejo_source());
    let id = JobId::new("job-1");
    let pool = state.pool.as_mut().unwrap();
    pool.restore_ci(&id);
    pool.hosts.get_mut("0").unwrap().accept = Some(wrq_core::PoolAccept {
        repositories: Some(vec!["other/project".into()]),
        ..Default::default()
    });
    for (legacy, expected) in [
        (
            crate::forge_adapter::LegacyCi::Named("internal".into()),
            "not accepted by accept.repositories (forge \"internal\", repository \"team/demo\")",
        ),
        (
            crate::forge_adapter::LegacyCi::Disabled,
            "not accepted by accept.repositories",
        ),
    ] {
        state.legacy_ci = legacy;
        state.restore_waiting_metadata();
        assert_eq!(
            state
                .pool
                .as_ref()
                .unwrap()
                .waiting_reason("0", &id)
                .as_deref(),
            Some(expected)
        );
        assert!(state.jobs["job-1"]
            .forgejo
            .as_ref()
            .unwrap()
            .forge_name
            .is_none());
    }
}

#[test]
fn restart_releases_image_pin_when_host_accept_policy_changes() {
    let platforms = ["linux/amd64", "linux/amd64"];
    let mut rig = Rig::new(&platforms);
    rig.step(0);
    rig.submit(container("job-1"));
    let id = JobId::new("job-1");
    let pool = rig.coordinator.state.pool.as_mut().unwrap();
    assert!(pool.admit_selected(|_, _| false).is_none());
    assert_eq!(pool.pinned_host(&id), Some("0"));
    rig.coordinator.save_when_due(true, 1).unwrap();

    let mut pool = crate::pool_config_tests::pool(&platforms);
    pool.hosts.get_mut("0").unwrap().accept = Some(wrq_core::PoolAccept {
        projects: Some(vec!["other".into()]),
        ..Default::default()
    });
    let root = rig.root.path();
    rig.coordinator = Manager::open_pool(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        pool,
        120_000,
    )
    .unwrap();
    rig.step(2);
    assert_eq!(rig.pool().host_state("0"), Some(HostState::Up));
    assert_eq!(rig.pool().host_state("1"), Some(HostState::Up));
    assert_eq!(rig.job("job-1").host.as_deref(), Some("1"));
    assert_eq!(rig.job("job-1").phase, Phase::Running);
}

#[test]
fn status_and_ls_report_the_assigned_hosts_current_state() {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("job-1"));
    rig.step(0);
    for (time, expected) in [(0, "up"), (31_000, "silent"), (151_000, "down")] {
        if time > 0 {
            rig.silence("0");
            rig.step(time);
        }
        for verb in ["status", "ls"] {
            let reply = rig
                .coordinator
                .handle(&crate::Request::new(verb), time)
                .unwrap();
            assert_eq!(reply.jobs[0].host.as_deref(), Some("0"));
            assert_eq!(reply.jobs[0].host_state.as_deref(), Some(expected));
        }
    }
}

// r[verify cluster.host-silence]
#[test]
fn a_silent_host_is_marked_down_and_stops_receiving_jobs() {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    rig.step(0);
    assert_eq!(rig.pool().host_state("0"), Some(HostState::Up));
    assert!(rig.pool().hosts["0"].available);
    rig.silence("0");
    rig.step(31_000);
    assert_eq!(
        rig.pool().host_state("0"),
        Some(HostState::Silent {
            since: wrq_core::UnixMillis::from_millis(30_000)
        })
    );
    rig.step(151_000);
    assert_eq!(
        rig.pool().host_state("0"),
        Some(HostState::Down {
            since: wrq_core::UnixMillis::from_millis(30_000)
        })
    );
    assert!(!rig.pool().hosts["0"].available);
    assert_eq!(rig.pool().host_state("1"), Some(HostState::Up));
    // Host 0 would win a tie between two idle hosts; down, it gets nothing.
    rig.submit(container("job-1"));
    rig.step(152_000);
    assert_eq!(rig.job("job-1").host.as_deref(), Some("1"));
    assert_eq!(rig.job("job-1").phase, Phase::Running);
}

// r[verify cluster.host-silence]
#[test]
fn queued_jobs_on_a_down_host_are_placed_elsewhere() {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    rig.submit(container("on-zero"));
    rig.submit(container("on-one"));
    rig.step(0);
    assert_eq!(rig.job("on-zero").host.as_deref(), Some("0"));
    assert_eq!(rig.job("on-one").host.as_deref(), Some("1"));
    // Both hosts are full (one general CPU each), so a third job waits in the queue.
    rig.submit(container("queued"));
    rig.step(1_000);
    assert_eq!(rig.job("queued").phase, Phase::Queued);
    rig.silence("0");
    rig.step(151_000);
    assert_eq!(
        rig.pool().host_state("0").map(HostState::name),
        Some("down")
    );
    assert_eq!(rig.job("queued").phase, Phase::Queued);
    // Host 1 frees up: the queued job goes there, not to the down host 0.
    rig.ended.lock().unwrap().insert("on-one".into());
    rig.step(152_000);
    rig.step(153_000);
    assert_eq!(rig.job("on-one").phase, Phase::Ended);
    assert_eq!(rig.job("queued").host.as_deref(), Some("1"));
    assert_eq!(rig.job("queued").phase, Phase::Running);
}
