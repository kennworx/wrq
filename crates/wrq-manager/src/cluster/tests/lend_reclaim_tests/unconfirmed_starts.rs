// r[verify sched.reclaim-failure]
#[test]
fn a_failed_move_keeps_the_model_job_waiting_with_the_reason_and_is_retried() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), false);
    let admission = lend_reclaim::reclaim(&mut coordinator, &mut |_, _| {
        Err(anyhow::anyhow!("update refused"))
    });
    assert!(admission.is_none());
    assert_eq!(coordinator.state.ledger.reclaims(), 0);
    assert_eq!(coordinator.state.ledger.failed_reclaims(), 1);
    coordinator.save_when_due(true, 1).unwrap();
    let saved = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    assert_eq!(
        crate::Store::load(&saved)
            .unwrap()
            .unwrap()
            .ledger
            .failed_reclaims(),
        1
    );
    let reason = coordinator.state.ledger.waiting_reason(&model).unwrap();
    assert!(
        reason.contains("job-3") && reason.contains("update refused"),
        "{reason}"
    );
    assert!(coordinator.state.ledger.admit_next().is_none());
    let retried = lend_reclaim::reclaim(&mut coordinator, &mut |_, _| Ok(())).unwrap();
    assert_eq!(retried.id, model);
    assert_eq!(coordinator.state.ledger.reclaims(), 1);
}

#[test]
fn an_unconfirmed_legacy_start_cannot_release_its_tla_ids() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), false);
    coordinator
        .state
        .ledger
        .note_borrower_may_be_on_tests(&JobId::new("job-3"));
    coordinator.state.jobs.get_mut("job-3").unwrap().attempt = None;
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut unused).is_none());
    let reason = coordinator.state.ledger.waiting_reason(&model).unwrap();
    assert!(
        reason.contains("job-3: no confirmed start on the tests pool"),
        "{reason}"
    );
}

#[test]
fn a_borrower_whose_start_never_returns_does_not_hold_up_reclaim() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), false);
    coordinator.state.jobs.get_mut("job-3").unwrap().attempt = None;
    let launch = stage(&mut coordinator);
    let tests_cpus = &launch.tests_pool.unwrap().ids;
    assert_eq!(tests_cpus, &[0, 1]);

    // No attempt appears and no container can be moved. A late start still uses the tests CPUs.
    let admission = lend_reclaim::reclaim(&mut coordinator, &mut unused).unwrap();
    assert_eq!(admission.id, model);
    assert!(admission.cpus.iter().all(|cpu| !tests_cpus.contains(cpu)));
    assert_eq!(coordinator.state.ledger.failed_reclaims(), 0);
    assert!(coordinator.state.jobs["job-3"]
        .lent_growth_pending
        .is_none());
    assert!(!grow(&mut coordinator, &mut unused));
}

// r[verify sched.direct-start]
#[test]
fn direct_lent_start_fences_reclaim_until_compose_returns() {
    check_direct_lent_start(false, false, false, false);
}

// r[verify sched.lent-uncertainty]
#[test]
fn ambiguous_lent_create_blocks_reclaim_and_reload_across_recovery() {
    check_direct_lent_start(true, false, false, true);
}

// r[verify sched.lent-uncertainty]
#[test]
fn ambiguous_lent_create_with_intact_state_settles_after_reboot() {
    check_direct_lent_start(true, false, false, false);
}

#[test]
fn ambiguous_lent_create_refuses_predecessor_rollback() {
    check_direct_lent_start(true, false, true, false);
}

// r[verify sched.direct-start]
#[test]
fn model_thaw_waits_for_direct_start_and_reclaim() {
    check_direct_lent_start(false, true, false, false);
}

#[test]
fn cancelling_frozen_model_never_unpauses_on_direct_borrower_ids() {
    check_direct_lent_start(false, true, false, true);
}
