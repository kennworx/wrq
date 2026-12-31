#[expect(dead_code, reason = "helper for partial reclaim scenarios")]
fn check_partial_reclaim(restored: bool) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, _) = lent(dir.path(), false);
    let borrower = JobId::new("job-3");
    assert!(!grow(&mut coordinator, &mut |_, _| Ok(())));
    let ledger = &mut coordinator.state.ledger;
    if restored {
        // Prior releases didn't record starts for lent shares.
        let mut saved = serde_json::to_value(&*ledger).unwrap();
        saved["pool_starts"]
            .as_object_mut()
            .unwrap()
            .remove("job-3")
            .unwrap();
        *ledger = serde_json::from_value(saved).unwrap();
    }
    for id in ["job-1", "job-2"] {
        assert!(ledger.confirm_tests_start(&JobId::new(id), 0));
        ledger.observe_load_profile(JobId::new(id), id.into(), Some(0), None, Some(100));
    }
    ledger.observe_load_demand(
        [
            (JobId::new("job-1"), (100, 100)),
            (JobId::new("job-2"), (100, 100)),
        ]
        .into(),
    );
    let mut config = ledger.config().clone();
    config.admit_by_load.enabled = true;
    ledger.reload(config);
    // The newcomer fits measured headroom, but not with the uncertain borrower.
    ledger.observe_cpu_loads(
        (0..12).map(|id| (id, [30.0; 2])).collect(),
        crate::service::now() + 60_000,
    );
    let tests_job = JobId::new("job-4");
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-4").unwrap(),
        3000,
    )
    .unwrap();
    let ledger = &mut coordinator.state.ledger;
    ledger.mark_ci(&tests_job);
    ledger.observe_load_demand([(tests_job.clone(), (500, 500))].into());
    assert!(ledger
        .clone()
        .admit_matching(|id| id == &tests_job)
        .is_some());
    assert!(ledger.hold(&tests_job));
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut |job, cpus| {
        assert_eq!(JobId::new(&job.id), borrower);
        assert_eq!(cpus, "0,1");
        anyhow::bail!("main moved, sidecar update refused")
    })
    .is_none());
    assert!(coordinator.state.ledger.release(&tests_job));
    assert!(coordinator
        .state
        .ledger
        .admit_matching(|id| id == &tests_job)
        .is_none());
    let mut retried = false;
    grow(&mut coordinator, &mut |_, cpus| {
        assert_eq!(cpus, "8,9,10,11");
        retried = true;
        Ok(())
    });
    assert!(retried);
    assert!(coordinator
        .state
        .ledger
        .admit_matching(|id| id == &tests_job)
        .is_some());
}

#[test]
fn failed_growth_partial_reclaim_reconciliation_and_reclaim_record_each_move() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), true);
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-4").unwrap(),
        3000,
    )
    .unwrap();
    let fourth = coordinator
        .state
        .ledger
        .admit_all()
        .into_iter()
        .find(|a| a.id == JobId::new("job-4"))
        .unwrap();
    started(&mut coordinator, "job-4", &fourth);
    assert!(coordinator.state.ledger.finish(&model));
    assert!(grow(&mut coordinator, &mut |job, _| if job.id == "job-3" {
        Err(anyhow::anyhow!("growth refused"))
    } else {
        Ok(())
    }));
    coordinator
        .state
        .ledger
        .submit(wrq_core::JobRequest {
            id: model,
            kind: wrq_core::JobKind::Tla,
            priority: None,
            cpus: None,
            memory_mib: None,
            size: Some(wrq_core::Size::Small),
        })
        .unwrap();
    assert!(
        lend_reclaim::reclaim(&mut coordinator, &mut |job, _| if job.id == "job-4" {
            Err(anyhow::anyhow!("reclaim refused"))
        } else {
            Ok(())
        })
        .is_none()
    );
    assert_eq!(
        coordinator.state.jobs["job-3"]
            .lent_move
            .as_ref()
            .unwrap()
            .cpu_ids,
        [0, 1]
    );
    assert!(!grow(&mut coordinator, &mut |_, _| Ok(())));
    assert_eq!(
        coordinator.state.jobs["job-3"]
            .lent_move
            .as_ref()
            .unwrap()
            .cpu_ids,
        [8, 9, 10, 11]
    );
    coordinator
        .state
        .jobs
        .get_mut("job-3")
        .unwrap()
        .lent_move
        .as_mut()
        .unwrap()
        .at_ms = 1;
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut |_, _| Ok(())).is_some());
    let moved = coordinator.state.jobs["job-3"].lent_move.as_ref().unwrap();
    assert_eq!(moved.cpu_ids, [0, 1]);
    assert!(moved.at_ms > 1);
}

#[test]
fn initial_reconciliation_and_restart_do_not_create_or_replace_a_growth_move() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), true);
    assert!(!grow(&mut coordinator, &mut |_, _| Ok(())));
    assert!(coordinator.state.jobs["job-3"].lent_move.is_none());
    assert!(coordinator.state.ledger.finish(&model));
    assert!(lend_reclaim::grow(&mut coordinator, 12, &mut |_, _| Ok(())).unwrap());
    let moved_at = coordinator.state.jobs["job-3"]
        .lent_move
        .as_ref()
        .unwrap()
        .at_ms;
    assert!(moved_at > 12);
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    coordinator.state = crate::Store::load(&store).unwrap().unwrap();
    coordinator.lent_moves.clear(); // the in-memory reconciliation cache is empty on restart
    assert!(!lend_reclaim::grow(&mut coordinator, 99, &mut |_, _| Ok(())).unwrap());
    assert_eq!(
        coordinator.state.jobs["job-3"]
            .lent_move
            .as_ref()
            .unwrap()
            .at_ms,
        moved_at
    );
}

#[test]
fn partial_reclaim_records_each_success_before_another_borrower_fails() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), false);
    // Hold `model` while admitting the second borrower onto the lent pool, then release it.
    assert!(coordinator.state.ledger.hold(&model));
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-4").unwrap(),
        3000,
    )
    .unwrap();
    let admission = coordinator
        .state
        .ledger
        .admit_all()
        .into_iter()
        .find(|a| a.id == JobId::new("job-4"))
        .unwrap();
    assert!(coordinator.state.ledger.release(&model));
    started(&mut coordinator, "job-4", &admission);
    let start = Instant::now();
    for (age_ms, expired) in [(0, false), (59_999, false), (60_000, true), (120_000, true)] {
        let (admission, _) = lend_reclaim::reclaim_timed(
            &mut coordinator,
            &mut |job, _| {
                if job.id == "job-4" {
                    Err(anyhow::anyhow!("refused"))
                } else {
                    Ok(())
                }
            },
            || start + Duration::from_millis(age_ms),
        );
        assert!(admission.is_none());
        let ledger = &mut coordinator.state.ledger;
        assert!(ledger.admit_next().is_none());
        assert_eq!(ledger.reclaims(), 0);
        let note = ledger.waiting_reason(&model).unwrap();
        assert_eq!(
            note.contains("reclaim deadline exceeded"),
            expired,
            "{note}"
        );
        assert!(note.contains("job-4: refused"), "{note}");
    }
    assert_eq!(
        coordinator.state.jobs["job-3"]
            .lent_move
            .as_ref()
            .unwrap()
            .cpu_ids,
        [0, 1]
    );
    assert!(coordinator.state.jobs["job-4"].lent_move.is_none());
    let moved = coordinator.state.jobs.get_mut("job-3").unwrap();
    moved.phase = wrq_runner::Phase::Running;
    assert_eq!(
        moved.lent_placement(&coordinator.state.ledger),
        Some("tests")
    );
    let now = crate::service::now();
    coordinator.state.ledger.cpu_loads = Some((
        wrq_core::UnixMillis::from_millis(now),
        [0, 1, 8, 9, 10, 11]
            .map(|id| (id, [if id < 2 { 95.0 } else { 5.0 }; 2]))
            .into(),
    ));
    let loads = crate::allocation_snapshot::capture(&coordinator.state, "fixture", now)
        .remove(0)
        .host
        .pool_loads
        .unwrap();
    assert!(!loads.members["job-3"].lent);
    assert!(!loads.members.contains_key("job-4"));
    assert!(coordinator.state.ledger.finish(&JobId::new("job-3")));
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut |_, _| Ok(())).is_some());
    assert_eq!(
        coordinator.state.jobs["job-4"]
            .lent_move
            .as_ref()
            .unwrap()
            .cpu_ids,
        [0, 1]
    );
}

#[test]
fn host_shows_remaining_lent_pool_without_borrowers_after_reclaim() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, _) = lent(dir.path(), false);
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut |_, _| Ok(())).is_some());
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
    assert_eq!(
        host["lent_pool"],
        serde_json::json!({"cpus":[10,11],"size":2,"used":0,"jobs":[],"load":null,"mode":"limit"})
    );
}

#[test]
fn failed_reclaim_only_reports_durable_changes_once() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, _) = lent(dir.path(), false);
    assert!(!grow(&mut coordinator, &mut |_, _| Ok(())));
    let (admission, changed) = lend_reclaim::reclaim_with_changes(&mut coordinator, &mut |_, _| {
        Err(anyhow::anyhow!("refused"))
    });
    assert!(admission.is_none());
    assert!(changed, "first attempt invalidates confirmed placement");
    let (admission, changed) = lend_reclaim::reclaim_with_changes(&mut coordinator, &mut |_, _| {
        Err(anyhow::anyhow!("refused again"))
    });
    assert!(admission.is_none());
    assert!(!changed, "placement is already pending");
    let (admission, changed) =
        lend_reclaim::reclaim_with_changes(&mut coordinator, &mut |_, _| Ok(()));
    assert!(admission.is_some());
    assert!(changed);
}
