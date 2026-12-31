fn grow(coordinator: &mut Manager<SqliteStore>, mover: lend_reclaim::Mover) -> bool {
    lend_reclaim::grow(coordinator, 1, mover).unwrap()
}

fn growth_after_model_exit(
    layout: (Option<&str>, Option<&str>),
    policy: wrq_core::CpuPolicy,
    expected: &[u32],
) -> (tempfile::TempDir, Manager<SqliteStore>) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut config = wrq_core::HostConfig::parse(CONFIG).unwrap();
    config.cpu_jobs.insert("gate".into(), policy);
    let facts = [0, 1, 8, 9, 10, 11].map(|id| wrq_core::CpuFacts {
        id,
        core_id: None,
        thread_siblings_list: None,
    });
    let mut topology = wrq_core::CpuTopology::parse(layout.0, layout.1, &facts).unwrap();
    topology.source = wrq_core::CpuTopologySource::Sysfs;
    coordinator.state.ledger.reload(config);
    coordinator.state.ledger.observe_topology(Some(topology));

    let model = crate::manager_tests::tla_submission();
    let model_id = JobId::new(&model.id);
    crate::fixtures::submit(&mut coordinator, model, 2000).unwrap();
    let admissions = coordinator.state.ledger.admit_all();
    assert_eq!(
        admissions.iter().find(|a| a.id == model_id).unwrap().cpus,
        [8, 9]
    );
    for id in ["job-2", "borrower"] {
        let submission = crate::fixtures::container_submission(id).unwrap();
        crate::fixtures::submit(&mut coordinator, submission, 3000).unwrap();
    }
    let admissions = coordinator.state.ledger.admit_all();
    let borrower = admissions
        .iter()
        .find(|a| a.id == JobId::new("borrower"))
        .unwrap();
    let share = borrower.tests_pool.as_ref().unwrap();
    assert!(share.lent);
    assert_eq!(share.ids, [10, 11]);
    started(&mut coordinator, "borrower", borrower);
    assert!(!grow(&mut coordinator, &mut |_, _| Ok(())));

    assert!(coordinator.state.ledger.finish(&model_id));
    let mut moves = Vec::new();
    let widened = grow(&mut coordinator, &mut |job, cpuset| {
        assert_eq!(job.id, "borrower");
        moves.push(cpuset.to_owned());
        Ok(())
    });
    let share = coordinator
        .state
        .ledger
        .running()
        .iter()
        .find(|a| a.id == borrower.id)
        .unwrap()
        .tests_pool
        .as_ref()
        .unwrap();
    assert_eq!(share.ids, expected);
    assert_eq!(widened, expected != [10, 11]);
    assert_eq!(
        coordinator.state.jobs["borrower"]
            .admitted
            .as_ref()
            .unwrap()
            .pool_size,
        Some(u32::try_from(expected.len()).unwrap())
    );
    if widened {
        assert_eq!(moves, [lend_reclaim::cpuset(expected)]);
    } else {
        assert_eq!(moves, [] as [String; 0]);
    }
    (dir, coordinator)
}

// r[verify sched.lent-growth]
#[test]
fn lent_growth_leaves_ineligible_efficiency_ids_idle() {
    growth_after_model_exit(
        (Some("0,1,10,11"), Some("8,9")),
        wrq_core::CpuPolicy::RequirePerformance,
        &[10, 11],
    );
}

// r[verify sched.lent-growth]
#[test]
fn lent_growth_adds_matching_ids_when_both_kinds_become_idle() {
    let (_dir, mut c) = growth_after_model_exit(
        (Some("0,1,9-11"), Some("8")),
        wrq_core::CpuPolicy::RequirePerformance,
        &[9, 10, 11],
    );
    let job = c.state.jobs.get_mut("borrower").unwrap();
    job.phase = wrq_runner::Phase::Running;
    let moved = job.lent_move.as_ref().unwrap();
    assert_eq!(moved.cpu_ids, [9, 10, 11]);
    let since_ms = moved.at_ms;
    let attempt = job.attempt_id();
    c.state.ledger.cpu_loads = Some((
        wrq_core::UnixMillis::from_millis(since_ms),
        [0, 1, 8, 9, 10, 11].map(|id| (id, [5.0; 2])).into(),
    ));
    let job = &c.state.jobs["borrower"];
    let view = crate::http_views::job(&c.state, job, "fixture", true).unwrap();
    let loads = crate::allocation_snapshot::capture(&c.state, "fixture", since_ms)
        .remove(0)
        .host
        .pool_loads
        .unwrap();
    assert_eq!(
        (
            view["lent_placement"].as_str(),
            loads.members.get(&attempt).copied()
        ),
        (
            Some("lent"),
            Some(crate::allocation_snapshot::PoolMember {
                lent: true,
                since_ms
            })
        )
    );

    // A confirmation naming the whole pool is not a match for this borrower's share.
    let job = c.state.jobs.get_mut("borrower").unwrap();
    job.lent_move.as_mut().unwrap().cpu_ids = vec![8, 9, 10, 11];
    assert_eq!(job.lent_placement(&c.state.ledger), Some("unknown"));
    let loads = crate::allocation_snapshot::capture(&c.state, "fixture", since_ms)
        .remove(0)
        .host
        .pool_loads
        .unwrap();
    assert_eq!(loads.members.get(&attempt), None);
}

#[test]
fn lent_growth_keeps_whole_pool_on_homogeneous_layout() {
    growth_after_model_exit(
        (None, None),
        wrq_core::CpuPolicy::RequirePerformance,
        &[8, 9, 10, 11],
    );
}

#[test]
fn lent_growth_keeps_whole_pool_without_required_kind() {
    growth_after_model_exit(
        (Some("0,1,10,11"), Some("8,9")),
        wrq_core::CpuPolicy::Any,
        &[8, 9, 10, 11],
    );
}

#[test]
fn growth_moves_borrowers_onto_the_whole_lent_pool_once_a_model_ends() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), true);
    assert!(!grow(&mut coordinator, &mut |_, _| Ok(())));
    assert!(coordinator.state.ledger.finish(&model));
    let calls = RefCell::new(Vec::new());
    assert!(grow(&mut coordinator, &mut |job, set| {
        calls.borrow_mut().push((job.id.clone(), set.to_owned()));
        Ok(())
    }));
    assert_eq!(
        *calls.borrow(),
        [("job-3".to_owned(), "8,9,10,11".to_owned())]
    );
    assert_eq!(
        coordinator.state.jobs["job-3"]
            .admitted
            .as_ref()
            .unwrap()
            .pool_size,
        Some(4)
    );
    let moved = coordinator.state.jobs["job-3"].lent_move.as_ref().unwrap();
    assert!(moved.at_ms > 1);
    assert_eq!(moved.cpu_ids, [8, 9, 10, 11]);
    assert!(!grow(&mut coordinator, &mut unused));
}

#[test]
fn the_wider_cpuset_is_saved_before_any_container_moves() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), true);
    coordinator.save_when_due(true, 0).unwrap();
    assert!(coordinator.state.ledger.finish(&model));
    let seen = RefCell::new(Vec::new());
    assert!(grow(&mut coordinator, &mut |_, _| {
        // A crash here reloads the saved state: it must already name the wider cpuset.
        let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
        let state = crate::Store::load(&store).unwrap().unwrap();
        let share = state
            .ledger
            .running()
            .iter()
            .find(|a| a.id == JobId::new("job-3"))
            .and_then(|a| a.tests_pool.clone())
            .unwrap();
        seen.borrow_mut().push(share.ids);
        Ok(())
    }));
    assert_eq!(*seen.borrow(), [vec![8, 9, 10, 11]]);
}

#[test]
fn a_growth_that_fails_part_way_is_recorded_and_retried() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), true);
    assert!(coordinator.state.ledger.finish(&model));
    // The borrower's first container may already be on the new ids when a later update fails.
    assert!(grow(&mut coordinator, &mut |_, _| Err(anyhow::anyhow!(
        "second container refused"
    ))));
    let now = crate::service::now();
    coordinator.state.ledger.cpu_loads = Some((
        wrq_core::UnixMillis::from_millis(now),
        [0, 1, 8, 9, 10, 11]
            .map(|id| (id, [if id >= 10 { 95.0 } else { 5.0 }; 2]))
            .into(),
    ));
    let loads = crate::allocation_snapshot::capture(&coordinator.state, "fixture", now)
        .remove(0)
        .host
        .pool_loads
        .unwrap();
    assert_eq!(loads.lent.unwrap().avg10.to_bits(), 50.0_f64.to_bits());
    assert!(!loads.members.contains_key("job-3"));
    let next = wrq_core::JobRequest {
        id: JobId::new("next"),
        kind: wrq_core::JobKind::Tla,
        priority: None,
        cpus: None,
        memory_mib: None,
        size: Some(wrq_core::Size::Small),
    };
    coordinator.state.ledger.submit(next).unwrap();
    assert!(coordinator.state.ledger.clone().admit_next().is_none());
    let plan = coordinator.state.ledger.next_reclaim().unwrap();
    assert_eq!(plan.borrowers, [JobId::new("job-3")]);
    // The same failure is tried again each tick, and a success ends the retries.
    let calls = RefCell::new(0);
    for _ in 0..2 {
        assert!(!grow(&mut coordinator, &mut |_, _| {
            *calls.borrow_mut() += 1;
            Err(anyhow::anyhow!("second container refused"))
        }));
    }
    assert_eq!(*calls.borrow(), 2);
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    coordinator.state = crate::Store::load(&store).unwrap().unwrap();
    coordinator.lent_moves.clear();
    assert!(!grow(&mut coordinator, &mut |_, set| {
        assert_eq!(set, "8,9,10,11");
        *calls.borrow_mut() += 1;
        Ok(())
    }));
    assert_eq!(*calls.borrow(), 3);
    assert_eq!(
        coordinator.state.jobs["job-3"]
            .lent_move
            .as_ref()
            .unwrap()
            .cpu_ids,
        [8, 9, 10, 11]
    );
    assert!(!grow(&mut coordinator, &mut unused));
}

#[test]
fn a_borrower_that_ends_stops_the_retry() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), true);
    assert!(coordinator.state.ledger.finish(&model));
    assert!(grow(&mut coordinator, &mut |_, _| Err(anyhow::anyhow!(
        "refused"
    ))));
    assert_eq!(coordinator.lent_moves.len(), 1);
    assert!(coordinator.state.ledger.finish(&JobId::new("job-3")));
    assert!(!grow(&mut coordinator, &mut unused));
    assert!(coordinator.lent_moves.is_empty());
}

#[test]
fn a_borrower_that_was_still_starting_is_grown_once_it_has_started() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), true);
    let attempt = coordinator
        .state
        .jobs
        .get_mut("job-3")
        .unwrap()
        .attempt
        .take();
    assert!(coordinator.state.ledger.finish(&model));
    assert!(grow(&mut coordinator, &mut unused));
    coordinator.state.jobs.get_mut("job-3").unwrap().attempt = attempt;
    let calls = RefCell::new(Vec::new());
    assert!(!grow(&mut coordinator, &mut |job, set| {
        calls.borrow_mut().push((job.id.clone(), set.to_owned()));
        Ok(())
    }));
    assert_eq!(
        *calls.borrow(),
        [("job-3".to_owned(), "8,9,10,11".to_owned())]
    );
}

// r[verify sched.lending-disable]
#[test]
fn growth_keeps_running_after_the_switch_is_turned_off() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), true);
    let mut config = coordinator.state.ledger.config().clone();
    config.lend_tla_as_pool = false;
    coordinator.state.ledger.reload(config);
    assert!(coordinator.state.ledger.finish(&model));
    assert!(grow(&mut coordinator, &mut |_, _| Ok(())));
}

#[test]
fn borrower_containers_end_up_on_the_tests_pool_cpuset() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("runner"),
        wrq_runner::RunnerConfig {
            host: "host".into(),
            ..Default::default()
        },
    )
    .unwrap();
    for name in ["main", "sidecar"] {
        let owner = format!("wrq.runner={}", runner.instance());
        let create = [
            "create",
            "--name",
            name,
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.job=job-3",
            "--label",
            "wrq.component=job",
            "--label",
            &owner,
            "--label",
            "wrq.host=host",
            "alpine:3.20",
            "sleep",
            "600",
        ];
        assert_eq!(fake.docker(&create).code, 0);
        assert_eq!(
            fake.docker(&["update", "--cpuset-cpus", "8-11", name]).code,
            0
        );
    }
    std::fs::create_dir(dir.path().join("coordinator")).unwrap();
    let (mut coordinator, model) = lent(&dir.path().join("coordinator"), false);
    let admission = lend_reclaim::reclaim(&mut coordinator, &mut |job, set| {
        lend_reclaim::move_job(&runner, job, set, false)
    })
    .unwrap();
    assert_eq!(admission.id, model);
    for (name, expected) in [("main", "0,1"), ("sidecar", "0,1")] {
        let value: serde_json::Value =
            serde_json::from_str(&fake.docker(&["inspect", name]).text()).unwrap();
        assert_eq!(value[0]["HostConfig"]["CpusetCpus"], expected, "{name}");
        assert_eq!(fake.docker(&["rm", "--force", name]).code, 0);
    }
}
