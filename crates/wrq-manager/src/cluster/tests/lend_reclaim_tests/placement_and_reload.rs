fn thaw_status(coordinator: &mut Manager<SqliteStore>, id: &JobId) -> crate::Progress {
    let id = id.to_string();
    let status = crate::progress_tests::call(coordinator, "status", Some(&id));
    let job = status.jobs.into_iter().find(|job| job.id == id).unwrap();
    assert!(job.frozen);
    job.progress.unwrap()
}

fn stage(coordinator: &mut Manager<SqliteStore>) -> Admission {
    let mut launch = coordinator
        .state
        .ledger
        .running()
        .iter()
        .find(|a| a.id == JobId::new("job-3"))
        .unwrap()
        .clone();
    lend_reclaim::stage_start(coordinator, &mut launch);
    launch
}

#[test]
fn published_pool_membership_is_invalid_between_container_updates() {
    use crate::sample_store::SampleStore;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut c, _) = lent(dir.path(), false);
    let now = crate::service::now();
    c.state.ledger.cpu_loads = Some((
        wrq_core::UnixMillis::from_millis(now),
        [0, 1, 8, 9, 10, 11]
            .map(|id| (id, [if id < 2 { 5.0 } else { 95.0 }; 2]))
            .into(),
    ));
    let mut cache = crate::jobs::ListViewCache::default();
    let snapshot = cache.publish(&mut c.state, "fixture");
    let store =
        crate::sample_store::SqliteSampleStore::open(&dir.path().join("recorded.sqlite")).unwrap();
    let record = |snapshot, time| {
        let rows = crate::allocation_snapshot::capture_snapshot(snapshot, "fixture", time);
        store.record_allocation(&rows).unwrap();
        store
            .read_allocations(i64::try_from(time).unwrap(), i64::try_from(time).unwrap())
            .unwrap()
            .remove(0)
            .figures
            .pool_loads
            .unwrap()
            .members
    };
    assert!(record(&snapshot, now)["job-3"].lent);
    let mut containers = ["lent", "lent"];
    assert!(lend_reclaim::reclaim(&mut c, &mut |_, _| {
        containers[0] = "tests";
        assert_eq!(containers, ["tests", "lent"]);
        let members = record(&snapshot, now + 1);
        assert!(!members.contains_key("job-3"));
        assert!(!members["job-1"].lent);
        containers[1] = "tests";
        Ok(())
    })
    .is_some());
    assert!(!record(&snapshot, now + 2).contains_key("job-3"));
    let fresh = cache.publish(&mut c.state, "fixture");
    assert!(!record(&fresh, now + 3)["job-3"].lent);
}

#[test]
fn staged_borrower_settles_using_tests_load_without_container_pressure() {
    use crate::sample_store::SampleStore;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut c, _) = lent(dir.path(), false);
    stage(&mut c);
    c.state.ledger.cpu_loads = Some((
        wrq_core::UnixMillis::from_millis(5_000),
        [0, 1, 8, 9, 10, 11]
            .map(|id| (id, [if id < 2 { 95.0 } else { 5.0 }; 2]))
            .into(),
    ));
    let mut attempt = crate::level_facts_tests::attempt_after("job-3", 0, &[]);
    attempt.ended_ms = Some(5_000);
    attempt.phase = wrq_runner::Phase::Ended;
    attempt.cleaned = true;
    attempt.outcome = Some(wrq_runner::Outcome::Passed);
    attempt.usage.samples.push(wrq_runner::WireSample {
        container_id: "main".into(),
        ts_ms: 5_000,
        cpu_usage: 1000,
        ..Default::default()
    });
    let snapshot = crate::allocation_snapshot::capture(&c.state, &attempt.host, 5_000);
    let store = c.samples.as_ref().unwrap();
    store.lock().unwrap().record_allocation(&snapshot).unwrap();
    c.observed("job-3", Ok(attempt), false).unwrap();
    let figures = c
        .samples
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .attempt_figures("job-3", 0)
        .unwrap()
        .unwrap();
    assert_eq!(figures.contended_share, Some(1.0));
}

#[test]
fn removing_the_reclaim_target_is_refused_on_reload_and_restart() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, _) = lent(dir.path(), false);
    let accepted = coordinator.state.ledger.config().clone();
    let new_text = CONFIG
        .replace("lend_tla_as_pool=true", "lend_tla_as_pool=false")
        .replace("general=[0,1]", "general=[]");
    let new_config = wrq_core::HostConfig::parse(&new_text).unwrap();
    let path = dir.path().join("host.toml");
    std::fs::write(&path, new_text).unwrap();
    coordinator.config_path = Some(path.clone());

    let error = coordinator.reload_config().unwrap_err().to_string();
    assert!(
        error.contains("reclaim") && error.contains("[cpus] general"),
        "{error}"
    );
    assert_eq!(coordinator.state.ledger.config(), &accepted);
    crate::Store::save(&mut coordinator.store, &coordinator.state).unwrap();
    drop(coordinator);

    let mut restarted = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        new_config.clone(),
        120_000,
    )
    .unwrap();
    assert_eq!(restarted.state.ledger.config(), &accepted);
    assert_eq!(
        restarted.state.ledger.next_reclaim().unwrap().general_cpus,
        [0, 1]
    );

    assert!(restarted.state.ledger.finish(&JobId::new("job-3")));
    restarted.config_path = Some(path);
    restarted.reload_config().unwrap();
    assert_eq!(restarted.state.ledger.config(), &new_config);
}

#[test]
fn a_cpu_layout_reload_cannot_put_staged_launch_ids_on_the_tla_side() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, _) = lent(dir.path(), false);
    stage(&mut coordinator);
    coordinator.state.jobs.get_mut("job-3").unwrap().attempt = None;
    let path = dir.path().join("host.toml");
    let swapped = CONFIG
        .replace("tla=[8,9,10,11]", "tla=[0,1]")
        .replace("general=[0,1]", "general=[8,9,10,11]")
        .replace("cpus=[0,1]", "cpus=[8,9,10,11]");
    std::fs::write(&path, swapped).unwrap();
    coordinator.config_path = Some(path.clone());
    assert!(coordinator
        .reload_config()
        .unwrap_err()
        .to_string()
        .contains("staged borrower"));
    // An unrelated change is still allowed while the start is outstanding.
    std::fs::write(
        path,
        CONFIG.replace("lend_tla_as_pool=true", "lend_tla_as_pool=false"),
    )
    .unwrap();
    coordinator.reload_config().unwrap();
    assert!(!coordinator.state.ledger.config().lend_tla_as_pool);
}

#[test]
fn a_reclaimed_borrower_protects_its_launch_ids_across_restart() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, _) = lent(dir.path(), false);
    let mut accepted = coordinator.state.ledger.config().clone();
    accepted.admit_by_load.enabled = true;
    accepted.admit_by_load.admit_below_load_pct = 40;
    accepted.admit_by_load.target_load_pct = 60;
    accepted.admit_by_load.contention_max_share = 0.05;
    coordinator.state.ledger.reload(accepted.clone());
    stage(&mut coordinator);
    coordinator.state.jobs.get_mut("job-3").unwrap().phase = wrq_runner::Phase::Running;
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut unused).is_some());
    coordinator.save_when_due(true, 1).unwrap();
    drop(coordinator);
    let swapped = CONFIG
        .replace("tla=[8,9,10,11]", "tla=[0,1]")
        .replace("general=[0,1]", "general=[8,9,10,11]")
        .replace("cpus=[0,1]", "cpus=[8,9,10,11]");
    let mut restarted = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        wrq_core::HostConfig::parse(&swapped).unwrap(),
        120_000,
    )
    .unwrap();
    assert!(restarted.state.jobs["job-3"].attempt.is_some());
    assert_eq!(
        restarted.state.ledger.config().admit_by_load,
        accepted.admit_by_load
    );
    assert_eq!(
        restarted.state.ledger.config().home(wrq_core::Side::Tla),
        [8, 9, 10, 11]
    );
    let path = dir.path().join("host.toml");
    std::fs::write(&path, swapped).unwrap();
    restarted.config_path = Some(path);
    assert!(restarted
        .reload_config()
        .unwrap_err()
        .to_string()
        .contains("staged borrower"));
    restarted.state.jobs.get_mut("job-3").unwrap().phase = wrq_runner::Phase::Ended;
    assert!(restarted.state.ledger.finish(&JobId::new("job-3")));
    restarted.reload_config().unwrap();
}

#[test]
fn reclaim_skips_a_started_borrower_before_its_first_move() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), false);
    stage(&mut coordinator);
    let admission = lend_reclaim::reclaim(&mut coordinator, &mut unused).unwrap();
    assert_eq!(admission.id, model);
    assert!(coordinator.state.jobs["job-3"].lent_move.is_none());
}

#[test]
fn failed_reclaim_preserves_a_staged_borrowers_first_move() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), false);
    stage(&mut coordinator);
    let attempt = coordinator
        .state
        .jobs
        .get_mut("job-3")
        .unwrap()
        .attempt
        .take();
    assert!(coordinator.state.ledger.hold(&model));
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-4").unwrap(),
        3000,
    )
    .unwrap();
    let admission = coordinator.state.ledger.admit_next().unwrap();
    assert!(coordinator.state.ledger.release(&model));
    assert_eq!(admission.id, JobId::new("job-4"));
    started(&mut coordinator, "job-4", &admission);
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut |job, _| {
        assert_eq!(job.id, "job-4");
        anyhow::bail!("update refused")
    })
    .is_none());
    assert!(coordinator.state.ledger.withdraw(&model));
    coordinator.state.jobs.get_mut("job-3").unwrap().attempt = attempt;
    assert!(!grow(&mut coordinator, &mut |_, _| Ok(())));
    assert_eq!(
        coordinator.state.jobs["job-3"]
            .lent_move
            .as_ref()
            .unwrap()
            .cpu_ids,
        [8, 9, 10, 11]
    );
}
