use crate::{lend_reclaim, Coordinator, SqliteStore};
use std::cell::RefCell;
use std::time::{Duration, Instant};
use wrq_core::{Admission, JobId};

// Reclaim fixtures can use synthetic grants and real receipt times.
const CONFIG: &str = "lend_tla_as_pool=true\n[cpus]\ntla=[8,9,10,11]\ngeneral=[0,1]\n\
    [memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n[sizes.small]\ncpus=2\nmemory='1GiB'\n\
    [admit_by_load]\nstart_confirm_secs=0\n";

fn started(coordinator: &mut Coordinator<SqliteStore>, id: &str, admission: &Admission) {
    let job = coordinator.state.jobs.get_mut(id).unwrap();
    job.phase = wrq_runner::Phase::Running;
    job.record_admission(admission, None, None);
    job.attempt = Some(
        serde_json::from_value(serde_json::json!({"host":"fixture", "started_ms":0, "ended_ms":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_ms":null, "steps":[], "diagnostics":[]})).unwrap(),
    );
}

/// Two jobs fill the tests pool, a third is lent every idle TLA id, and a TLA job waits.
pub(crate) fn lent(dir: &std::path::Path, tla_first: bool) -> (Coordinator<SqliteStore>, JobId) {
    let mut coordinator = crate::fixtures::basic(dir).unwrap();
    coordinator
        .state
        .ledger
        .reload(wrq_core::HostConfig::parse(CONFIG).unwrap());
    let submit = |coordinator: &mut Coordinator<SqliteStore>, submission| {
        crate::fixtures::submit(coordinator, submission, 2000).unwrap();
    };
    let model = crate::coordinator_tests::tla_submission();
    let model_id = JobId::new(&model.id);
    if tla_first {
        submit(&mut coordinator, model.clone());
        let initial = coordinator.state.ledger.admit_all();
        assert_eq!(initial.len(), 2);
        for admission in &initial {
            started(&mut coordinator, &admission.id.to_string(), admission);
        }
    }
    for id in ["job-2", "job-3"] {
        submit(
            &mut coordinator,
            crate::fixtures::container_submission(id).unwrap(),
        );
    }
    let admitted = coordinator.state.ledger.admit_all();
    let borrower = admitted.last().unwrap().clone();
    assert!(borrower.tests_pool.as_ref().unwrap().lent);
    for admission in &admitted {
        started(&mut coordinator, &admission.id.to_string(), admission);
    }
    if !tla_first {
        submit(&mut coordinator, model);
    }
    (coordinator, model_id)
}

fn unused(_: &crate::Job, _: &str) -> anyhow::Result<()> {
    panic!("no borrower should be moved");
}

#[test]
fn start_confirmation_deadline_keeps_a_timely_lent_receipt_until_growth_settles() {
    use wrq_runner::Phase;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut config = wrq_core::HostConfig::parse(CONFIG).unwrap();
    coordinator.state.ledger.reload(config.clone());
    let submit = |coordinator: &mut Coordinator<SqliteStore>, id| {
        crate::fixtures::submit(
            coordinator,
            crate::fixtures::container_submission(id).unwrap(),
            2_000,
        )
        .unwrap();
    };
    submit(&mut coordinator, "job-2");
    assert_eq!(coordinator.state.ledger.admit_all().len(), 2);
    config.admit_by_load.start_confirm_secs = 120;
    coordinator.state.ledger.reload(config);
    submit(&mut coordinator, "borrower");

    let receipt = crate::service::now();
    let deadline = receipt + 1_000;
    let admission = coordinator
        .state
        .ledger
        .admit_if(|_| true, |_| true, || (None, deadline - 120_000))
        .unwrap();
    let id = admission.id.clone();
    assert!(coordinator.state.ledger.starts_on_lent_cpus(&id));
    let job = coordinator.state.jobs.get_mut("borrower").unwrap();
    job.phase = Phase::Running;
    job.record_admission(&admission, None, None);
    job.start_confirmation_instance = Some("local-runner".into());
    let mut report = crate::pool_service_tests::ended_attempt();
    report.id = "borrower".into();
    report.phase = Phase::Running;
    report.outcome = None;
    report.ended_ms = None;
    coordinator
        .receive_observation("borrower", Ok(report), false)
        .unwrap();
    assert!(coordinator.state.jobs["borrower"].attempt.is_some());

    // The scan finds nothing to requeue even if the cpuset move takes past the deadline.
    assert_eq!(
        coordinator
            .requeue_closed_starts(deadline, &[id.clone()].into())
            .unwrap(),
        Vec::<String>::new()
    );
    let ledger = &mut coordinator.state.ledger;
    assert!(
        ledger.starts_on_lent_cpus(&id),
        "receipt did not settle the cpuset"
    );
    // The ledger step that growth uses once the cpuset move succeeds.
    assert!(ledger.confirm_pool_start(&id, deadline));
    assert!(!ledger.starts_on_lent_cpus(&id));
    assert_eq!(coordinator.state.jobs["borrower"].attempt_number, 0);
}

#[test]
fn a_model_job_arriving_while_every_tla_id_is_lent_starts_after_the_borrowers_moved() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), false);
    assert!(coordinator.state.ledger.clone().admit_next().is_none());
    let calls = RefCell::new(Vec::new());
    let admission = lend_reclaim::reclaim(&mut coordinator, &mut |job, set| {
        calls.borrow_mut().push((job.id.clone(), set.to_owned()));
        Ok(())
    })
    .unwrap();
    assert_eq!(admission.id, model);
    assert_eq!(admission.cpus.len(), 2);
    assert_eq!(*calls.borrow(), [("job-3".to_owned(), "0,1".to_owned())]);
    assert_eq!(coordinator.state.ledger.reclaims(), 1);
    let share = coordinator
        .state
        .ledger
        .running()
        .iter()
        .find(|a| a.id == JobId::new("job-3"))
        .and_then(|a| a.tests_pool.clone())
        .unwrap();
    assert_eq!((share.ids, share.lent), (vec![0, 1], false));
    let admitted = coordinator.state.jobs["job-3"].admitted.as_ref().unwrap();
    assert_eq!(admitted.pool_size, Some(2));
    let moved = coordinator.state.jobs["job-3"].lent_move.as_ref().unwrap();
    assert!(moved.at_ms > 0);
    assert_eq!(moved.cpu_ids, [0, 1]);
    let encoded = serde_json::to_value(&coordinator.state.jobs["job-3"]).unwrap();
    let restored: crate::Job = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(restored.lent_move.unwrap().cpu_ids, [0, 1]);
    let mut old = encoded;
    old.as_object_mut().unwrap().remove("lent_move");
    let restored: crate::Job = serde_json::from_value(old).unwrap();
    assert!(restored.lent_move.is_none());
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut unused).is_none());
}

#[test]
fn load_freeze_relieve_saturation_after_ci_reclaim() {
    use crate::controls::Step;
    use crate::overload_freeze::refresh;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut c, model) = legacy_lent_ci(dir.path());
    let borrower = JobId::new("job-3");
    c.state.jobs.get_mut("job-3").unwrap().phase = wrq_runner::Phase::Running;
    let mut config = c.state.ledger.config().clone();
    config.admit_by_load.enabled = true;
    config.forges.insert(
        "forgejo".into(),
        wrq_core::ForgeConfig::Forgejo(crate::overload_freeze_tests::forgejo_config()),
    );

    c.state.ledger.reload(config);
    c.state.jobs.get_mut("job-3").unwrap().ci_freeze_ready = true;
    let grant = lend_reclaim::reclaim(&mut c, &mut |job, cpus| {
        assert_eq!(job.id, "job-3");
        assert_eq!(cpus, "0,1");
        Ok(())
    })
    .unwrap();
    assert_eq!(grant.id, model);
    assert_eq!(grant.cpus, [8, 9]);
    assert!(!c.state.jobs["job-3"].frozen);

    // The confirmed reclaim keeps its eligibility across a coordinator restart.
    let saved = serde_json::to_value(&c.state.ledger).unwrap();
    c.state.ledger = serde_json::from_value(saved).unwrap();
    let base = Instant::now();
    let hot = |ledger: &mut wrq_core::Ledger, at| {
        ledger.note_load_sample_end(Some(base + Duration::from_millis(at)));
        ledger.observe_cpu_loads([(0, [95.0, 60.0]), (1, [95.0, 60.0])].into(), at);
    };
    hot(&mut c.state.ledger, 1000);
    assert!(refresh(&mut c, 1000));
    assert_eq!(c.state.jobs["job-3"].next_step(), Step::Freeze(true));

    let mut attempt = crate::level_facts_tests::attempt_after("job-3", 0, &[]);
    attempt.frozen = true;
    attempt.overload_freeze.since_ms = Some(1000);
    c.observed("job-3", Ok(attempt.clone()), false).unwrap();
    assert!(refresh(&mut c, 1001));
    hot(&mut c.state.ledger, 120_999);
    assert!(!refresh(&mut c, 120_999));
    assert!(refresh(&mut c, 121_000));
    assert_eq!(c.state.jobs["job-3"].next_step(), Step::Freeze(false));

    attempt.frozen = false;
    attempt.overload_freeze.since_ms = None;
    attempt.overload_freeze.total_ms = 120_000;
    c.observed("job-3", Ok(attempt), false).unwrap();
    assert!(refresh(&mut c, 121_001));
    hot(&mut c.state.ledger, 122_000);
    assert!(!refresh(&mut c, 122_000));
    assert!(!c.state.ledger.is_frozen(&borrower));
    assert!(c.state.ledger.running().contains(&grant));
}

#[test]
fn load_freeze_recovers_pre_upgrade_reclaims() {
    for staged in [false, true] {
        check_pre_upgrade_reclaim(staged);
    }
}

fn check_pre_upgrade_reclaim(staged: bool) {
    use crate::controls::Step;
    use crate::overload_freeze::refresh;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut c, model) = legacy_lent_ci(dir.path());
    let borrower = JobId::new("job-3");
    let mut config = c.state.ledger.config().clone();
    config.admit_by_load.enabled = true;
    config.forges.insert(
        "forgejo".into(),
        wrq_core::ForgeConfig::Forgejo(crate::overload_freeze_tests::forgejo_config()),
    );

    c.state.ledger.reload(config.clone());
    if staged {
        stage(&mut c);
    }
    let job = c.state.jobs.get_mut("job-3").unwrap();
    job.phase = wrq_runner::Phase::Running;
    job.ci_freeze_ready = true;
    if !staged {
        // An individual move can be recorded before the whole reclaim is committed.
        job.lent_move = Some(crate::model::LentMove {
            at_ms: 1,
            cpu_ids: vec![0, 1],
        });
        assert!(!c.state.restore_pool_allocations());
        let saved = serde_json::to_value(&c.state.ledger).unwrap();
        assert!(saved["load_freeze_order"].get("job-3").is_none());
    }
    let grant = lend_reclaim::reclaim(&mut c, &mut |_, _| {
        assert!(!staged, "the staged borrower is already on tests CPUs");
        Ok(())
    })
    .unwrap();
    assert_eq!(grant.id, model);
    started(&mut c, &grant.id.to_string(), &grant);
    let mut saved = serde_json::to_value(&c.state.ledger).unwrap();
    let fields = saved.as_object_mut().unwrap();
    fields.remove("load_freeze_order");
    fields.remove("tests_entry_order");
    c.state.ledger = serde_json::from_value(saved).unwrap();
    c.save_when_due(true, 10).unwrap();
    drop(c);

    let mut c = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    assert!(
        !c.state.restore_pool_allocations(),
        "recovery is idempotent"
    );
    assert_eq!(
        c.state
            .ledger
            .load_freeze_candidate(|id| c.state.jobs[&id.to_string()].freeze_ready()),
        Some(&borrower)
    );
    c.state.ledger.note_load_sample_end(Some(Instant::now()));
    c.state
        .ledger
        .observe_cpu_loads([(0, [95.0, 60.0]), (1, [95.0, 60.0])].into(), 1000);
    assert!(refresh(&mut c, 1000));
    assert_eq!(c.state.jobs["job-3"].next_step(), Step::Freeze(true));
    assert!(c.state.ledger.running().contains(&grant));
}

#[test]
fn load_freeze_recovers_mixed_tests_entry_order() {
    for (move_at, expected) in [(1000, "job-4"), (40_000, "job-3"), (0, "job-4")] {
        check_mixed_tests_entry_order(move_at, expected);
    }
}

fn check_mixed_tests_entry_order(move_at: u64, expected: &str) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut c, _) = legacy_lent_ci(dir.path());
    let mut config = c.state.ledger.config().clone();
    config.admit_by_load.enabled = true;
    config.admit_by_load.ramp_max_secs = 1;
    config.admit_by_load.warmup_secs = 0;
    c.state.ledger.reload(config.clone());
    c.state.jobs.get_mut("job-3").unwrap().phase = wrq_runner::Phase::Running;
    assert!(lend_reclaim::reclaim(&mut c, &mut |_, _| Ok(())).is_some());
    let job = c.state.jobs.get_mut("job-3").unwrap();
    job.lent_move.as_mut().unwrap().at_ms = move_at;

    let ledger = &mut c.state.ledger;
    assert!(ledger.finish(&JobId::new("job-2")));
    for (name, measured) in [("job-1", 50), ("job-3", 500)] {
        let id = JobId::new(name);
        assert!(ledger.confirm_tests_start(&id, 1000));
        ledger.observe_load_profile(id, name.into(), Some(1000), None, Some(measured));
    }
    // Leave room for the next start even before both live readings enter the pool windows.
    ledger.observe_cpu_loads([(0, [5.0; 2]), (1, [5.0; 2])].into(), 31_000);
    let direct = JobId::new("job-4");
    crate::fixtures::submit(
        &mut c,
        crate::fixtures::container_submission("job-4").unwrap(),
        30_000,
    )
    .unwrap();
    let ledger = &mut c.state.ledger;
    ledger.mark_ci(&direct); // Keep this start in tests to exercise its entry order.
    ledger.observe_load_demand(
        ["job-1", "job-3", "job-4"]
            .into_iter()
            .map(|name| (JobId::new(name), (500, 500)))
            .collect(),
    );
    let admission = ledger.admit_next().unwrap();
    assert_eq!(admission.id, direct);
    assert!(!admission.tests_pool.as_ref().unwrap().lent);
    assert!(ledger.confirm_tests_start(&direct, 30_000));
    started(&mut c, "job-4", &admission);
    c.state.jobs.get_mut("job-4").unwrap().phase = wrq_runner::Phase::Running;

    let mut saved = serde_json::to_value(&c.state.ledger).unwrap();
    saved.as_object_mut().unwrap().remove("tests_entry_order");
    let order = saved["load_freeze_order"].as_object_mut().unwrap();
    assert!(order.remove("job-3").is_some());
    assert!(order.contains_key("job-4"));
    c.state.ledger = serde_json::from_value(saved).unwrap();
    c.save_when_due(true, 50_000).unwrap();
    drop(c);

    let c = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    assert_eq!(
        c.state.ledger.load_freeze_candidate(|_| true),
        Some(&JobId::new(expected))
    );
}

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
        now,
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

#[test]
fn direct_lent_start_fences_reclaim_until_compose_returns() {
    check_direct_lent_start(false, false, false, false);
}

#[test]
fn ambiguous_lent_create_blocks_reclaim_and_reload_across_recovery() {
    check_direct_lent_start(true, false, false, true);
}

#[test]
fn ambiguous_lent_create_with_intact_state_settles_after_reboot() {
    check_direct_lent_start(true, false, false, false);
}

#[test]
fn ambiguous_lent_create_refuses_predecessor_rollback() {
    check_direct_lent_start(true, false, true, false);
}

#[test]
fn model_thaw_waits_for_direct_start_and_reclaim() {
    check_direct_lent_start(false, true, false, false);
}

#[test]
fn cancelling_frozen_model_never_unpauses_on_direct_borrower_ids() {
    check_direct_lent_start(false, true, false, true);
}

fn check_direct_lent_start(ambiguous: bool, thaw: bool, rollback: bool, missing: bool) {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut config = wrq_core::HostConfig::parse(CONFIG).unwrap();
    coordinator.state.ledger.reload(config.clone());
    for id in ["job-2", "job-3"] {
        let mut submission = crate::fixtures::container_submission(id).unwrap();
        if thaw && id == "job-3" {
            submission.job_file = submission.job_file.replace("cpus=1", "cpus=3");
        }
        crate::fixtures::submit(&mut coordinator, submission, 2000).unwrap();
    }
    // Seed the full tests pool before checking an actual-room direct lent start.
    for id in ["job-1", "job-2"] {
        assert!(coordinator.state.ledger.admit_next().is_some());
        assert!(coordinator
            .state
            .ledger
            .confirm_tests_start(&JobId::new(id), 0));
    }
    config.admit_by_load.enabled = true;
    coordinator.state.ledger.reload(config);
    let model = crate::coordinator_tests::tla_submission();
    let model_id = JobId::new(&model.id);
    let mut model_runner = None;
    if thaw {
        crate::fixtures::submit(&mut coordinator, model.clone(), 0).unwrap();
        let admitted = coordinator
            .state
            .ledger
            .admit_matching(|id| id == &model_id)
            .unwrap();
        let job = coordinator.state.jobs.get_mut(&model.id).unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.record_admission(&admitted, None, None);
        let mut freeze = crate::Request::new("freeze");
        freeze.id = Some(model.id.clone());
        coordinator.control(&freeze).unwrap();
        coordinator
            .observed(&model.id, Err(anyhow::anyhow!("pause refused")), false)
            .unwrap();
        let runner = wrq_runner::Runner::open(
            dir.path().join("model-runner"),
            wrq_runner::RunnerConfig::default(),
        )
        .unwrap();
        let tree = dir.path();
        std::fs::write(
            tree.join("freeze.yml"),
            "services: {job: {image: 'alpine:3.20', command: [sleep, '600']}}",
        )
        .unwrap();
        let file = wrq_core::JobFile::parse("[jobs.fixture]\nkind='container'\ncompose='freeze.yml'\nservice='job'\ncpus=2\nmemory='1MiB'\ntimeout='1h'").unwrap();
        runner
            .start(wrq_runner::RunRequest {
                id: &model.id,
                tree,
                job: file.job("fixture").unwrap(),
                cpu_ids: &admitted.cpus,
                tests_pool: None,
                args: &[],
                project: "fixture",
                worktree: "fixture",
                owner: None,
            })
            .unwrap();
        assert_eq!(coordinator.state.ledger.lent_pool_ids(), [10, 11]);
        assert!(coordinator
            .state
            .ledger
            .admit_matching(|id| id == &JobId::new("job-3"))
            .is_none());
        let paused = runner.set_frozen(&model.id, true).unwrap();
        coordinator.observed(&model.id, Ok(paused), false).unwrap();
        model_runner = Some(runner);
    }
    coordinator.state.ledger.observe_cpu_loads(
        [0, 1, 8, 9, 10, 11]
            .map(|cpu| (cpu, [if cpu < 2 { 74.0 } else { 3.0 }; 2]))
            .into(),
        0,
    );
    let admissions = coordinator.state.ledger.admit_all();
    let launch = admissions.last().unwrap().clone();
    assert_eq!(launch.id, JobId::new("job-3"));
    lend_reclaim::record_lent_start(&mut coordinator, &launch);
    assert_eq!(launch.tests_pool.as_ref().unwrap().ids, [8, 9, 10, 11]);
    coordinator.state.jobs.get_mut("job-3").unwrap().phase = wrq_runner::Phase::Running;
    coordinator.save_when_due(true, 2000).unwrap();
    let conflicting = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1,8,9,10,11]\n[memory]\ntotal='64GiB'\nreserve='1GiB'",
    )
    .unwrap();
    assert!(crate::reload::validate_launch_cpus(&coordinator.state, &conflicting).is_err());

    let start = Instant::now();
    if thaw && !missing {
        assert!(coordinator.state.ledger.unfreeze(&model_id));
        assert_eq!(coordinator.thaw(), 0);
        for (age, expired) in [(0, false), (60, true)] {
            assert!(
                lend_reclaim::reclaim_timed(&mut coordinator, &mut unused, || start
                    + Duration::from_secs(age))
                .0
                .is_none()
            );
            assert_eq!(coordinator.thaw(), 0);
            let progress = thaw_status(&mut coordinator, &model_id);
            let note = progress
                .waiting_for
                .as_deref()
                .expect("frozen model has a reclaim reason");
            assert!(note.contains("still starting on lent CPUs"), "{note}");
            assert_eq!(
                note.contains("reclaim deadline exceeded"),
                expired,
                "{note}"
            );
            assert!(progress.describe().unwrap().contains(note));
        }
    } else if !thaw {
        crate::fixtures::submit(&mut coordinator, model, 0).unwrap();
        for (age, expired) in [(0, false), (60, true)] {
            assert!(
                lend_reclaim::reclaim_timed(&mut coordinator, &mut unused, || start
                    + Duration::from_secs(age))
                .0
                .is_none()
            );
            let note = coordinator.state.ledger.waiting_reason(&model_id).unwrap();
            assert!(note.contains("still starting on lent CPUs"));
            assert_eq!(
                note.contains("reclaim deadline exceeded"),
                expired,
                "{note}"
            );
            assert!(coordinator.state.ledger.starts_on_lent_cpus(&launch.id));
        }
    }

    let runner = wrq_runner::Runner::open(
        dir.path().join("runner"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let job = coordinator.state.jobs.get_mut("job-3").unwrap();
    std::fs::write(job.tree.join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    depends_on: [sidecar]\n  sidecar:\n    image: alpine:3.20\n    command: [sleep, '600']\n").unwrap();
    if ambiguous {
        let runner_root = dir.path().join("runner");
        let _interrupted = tempfile::NamedTempFile::new_in(&runner_root).unwrap();
        assert!(!runner.lent_create_pending("job-3").unwrap());
        let root_clone = runner_root.clone();
        fake.on_call(move |_, op| {
            if op.starts_with("compose ") && op.contains(" create ") {
                let marker = root_clone.join("lent-create-job-3");
                let ok = std::fs::metadata(&marker).is_ok_and(|m| m.len() > 0);
                assert!(ok, "missing lent-create-job-3 marker before compose create");
                return Some(Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "ambiguous lent create (exit status: 124)",
                )));
            }
            None
        });
    }
    let attempt =
        crate::service::start_job(coordinator.forge, &runner, job, &launch, None, None, None)
            .unwrap();
    assert_eq!(runner.lent_create_pending("job-3").unwrap(), ambiguous);
    if ambiguous {
        assert!(attempt.cleaned && runner.resources("job-3").unwrap().is_empty());
        assert!(
            matches!(&attempt.outcome, Some(wrq_runner::Outcome::Error(reason)) if reason.contains("124")),
            "{:?}",
            attempt.outcome
        );
        coordinator.state =
            crate::Store::load(&SqliteStore::open(&dir.path().join("state.sqlite")).unwrap())
                .unwrap()
                .unwrap();
        crate::service::observe_running(
            &mut coordinator,
            &runner,
            "job-3",
            runner.recover_attempt("job-3").map_err(Into::into),
        )
        .unwrap();
        assert!(coordinator.state.ledger.starts_on_lent_cpus(&launch.id));
        assert!(coordinator.state.jobs["job-3"]
            .fault
            .as_ref()
            .unwrap()
            .contains("settlement unknown"));
        assert!(crate::reload::validate_launch_cpus(&coordinator.state, &conflicting).is_err());
        assert!(coordinator.state.ledger.admit_next().is_none());
        if rollback {
            std::fs::create_dir_all(dir.path().join("versions/2.3.4")).unwrap();
            std::fs::write(
                dir.path().join("update-switch.json"),
                r#"{"previous":"1.2.3","target":"2.3.4","schema":4,"admitted":[]}"#,
            )
            .unwrap();
            let error =
                crate::update_apply::settle_failed_apply(dir.path(), "1.2.3", "2.3.4", "fixture")
                    .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("rollback refused: ledger schema"),
                "{error:#}"
            );
            return;
        }
        assert_eq!(
            fake.docker(&[
                "create",
                "--name",
                "late-sidecar",
                "--label",
                "wrq.managed=true",
                "--label",
                "wrq.job=job-3",
                "--label",
                &format!("wrq.runner={}", runner.instance()),
                "--label",
                &format!("wrq.host={}", runner.config().host),
                "alpine:3.20",
            ])
            .code,
            0
        );
        assert_eq!(runner.resources("job-3").unwrap().len(), 1);
        if missing {
            let db = wrq_runner::SqliteAttemptDb::open(&dir.path().join("runner")).unwrap();
            wrq_runner::AttemptStore::delete_attempt(&db, "job-3").unwrap();
            wrq_runner::AttemptLogStore::delete_logs(&db, "job-3").unwrap();
        }
        let observe = |coordinator: &mut Coordinator<SqliteStore>| {
            crate::service::observe_running(
                coordinator,
                &runner,
                "job-3",
                runner.recover_attempt("job-3").map_err(Into::into),
            )
            .unwrap();
        };
        observe(&mut coordinator);
        assert!(runner.lent_create_pending("job-3").unwrap());
        std::fs::write(dir.path().join("runner/lent-create-job-3"), "previous boot").unwrap();
        observe(&mut coordinator);
        assert!(!runner.lent_create_pending("job-3").unwrap());
        assert!(runner.resources("job-3").unwrap().is_empty());
        assert_eq!(coordinator.state.ledger.admit_next().unwrap().id, model_id);
        return;
    }
    assert_eq!(attempt.phase, wrq_runner::Phase::Running);
    started(&mut coordinator, "job-3", &launch);
    let containers = runner.resources("job-3").unwrap();
    assert_eq!(containers.len(), 2);
    let cpuset = |id: &str| {
        let value: serde_json::Value =
            serde_json::from_str(&fake.docker(&["inspect", id]).text()).unwrap();
        value[0]["HostConfig"]["CpusetCpus"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert!(containers.iter().all(|id| cpuset(id) == "8-11"));
    if let Some(model_runner) = model_runner {
        let id = model_id.to_string();
        if missing {
            let mut record = model_runner.attempt(&id).unwrap();
            record.expectation = Some(wrq_core::Expectation::Pass);
            model_runner.save_attempt(&record).unwrap();
            std::fs::write(model_runner.directory(&id).join("exec.json"), r#"{"engine":"tlx","spec":"model","options":[],"cpus":2,"memory_mib":64,"cap_secs":3600,"identity":"test"}"#).unwrap();
        }
        let before = fake.calls().len();
        assert_eq!(
            model_runner.cancel(&id).unwrap().outcome,
            Some(wrq_runner::Outcome::Cancelled)
        );
        if missing {
            assert!(fake.calls()[before..]
                .iter()
                .all(|call| !call.starts_with("unpause ")));
            runner.cancel("job-3").unwrap();
            return;
        }
    }
    assert!(!grow(&mut coordinator, &mut unused));
    assert!(!coordinator.state.ledger.starts_on_lent_cpus(&launch.id));
    let (admission, _) = lend_reclaim::reclaim_timed(
        &mut coordinator,
        &mut |job, ids| lend_reclaim::move_job(&runner, job, ids, false),
        || start + Duration::from_secs(61),
    );
    if thaw {
        assert!(admission.is_none());
        assert!(thaw_status(&mut coordinator, &model_id)
            .waiting_for
            .is_none());
        assert_eq!(coordinator.thaw(), 1);
        assert!(!coordinator.state.jobs[&model_id.to_string()].frozen);
    } else {
        assert_eq!(admission.unwrap().id, model_id);
    }
    assert!(containers.iter().all(|id| cpuset(id) == "0,1"));
    runner.cancel("job-3").unwrap();
}

fn thaw_status(coordinator: &mut Coordinator<SqliteStore>, id: &JobId) -> crate::Progress {
    let id = id.to_string();
    let status = crate::progress_tests::call(coordinator, "status", Some(&id));
    let job = status.jobs.into_iter().find(|job| job.id == id).unwrap();
    assert!(job.frozen);
    job.progress.unwrap()
}

fn stage(coordinator: &mut Coordinator<SqliteStore>) -> Admission {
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
        now,
        [0, 1, 8, 9, 10, 11]
            .map(|id| (id, [if id < 2 { 5.0 } else { 95.0 }; 2]))
            .into(),
    ));
    let mut cache = crate::jobs::ListViewCache::default();
    let snapshot = cache.publish(&mut c.state, "fixture");
    let store =
        crate::sample_store::SqliteSampleStore::open(&dir.path().join("recorded.sqlite")).unwrap();
    let record = |snapshot, time| {
        crate::allocation_recorder::record_tick(&store, snapshot, "fixture", time).unwrap();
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
        5_000,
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
    store
        .lock()
        .unwrap()
        .record_allocation(&snapshot[0])
        .unwrap();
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

    let mut restarted = Coordinator::open(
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
    let mut restarted = Coordinator::open(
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

// Simulate an older CI attempt without confirmed socket placement.
fn legacy_lent_ci(dir: &std::path::Path) -> (Coordinator<SqliteStore>, JobId) {
    let (mut coordinator, model) = lent(dir, false);
    let config = crate::forgejo_ci_tests::host("http://unused", "/t", "/cfg");
    let ci = crate::forgejo_job::ci_job_request(
        "handle",
        "owner/repo",
        crate::forgejo_job::CiProfile::DEFAULT,
        config.only_forgejo().unwrap(),
    );
    let job = coordinator.state.jobs.get_mut("job-3").unwrap();
    job.ci = Some(ci.unwrap());
    job.forgejo_job_named = true;
    (coordinator, model)
}

#[test]
fn reclaim_moves_admitted_ci_even_after_ci_lending_is_disabled() {
    use crate::forgejo_ci::FORGET_AFTER_MS;
    use crate::forgejo_ci_tests::{host, waiting};
    use crate::forgejo_job::ci_job_id;

    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut config =
        wrq_core::HostConfig::parse(&format!("lend_ci_as_pool=true\n{CONFIG}")).unwrap();
    config.forges = host("http://unused", "/t", "/cfg").forges;
    coordinator.state.ledger.reload(config.clone());
    assert!(coordinator.state.ledger.admit_next().is_some());
    coordinator
        .place_ci_jobs(&waiting(&["borrower"]), 5, FORGET_AFTER_MS)
        .unwrap();
    let id = ci_job_id("borrower");
    let borrower = coordinator.state.ledger.admit_next().unwrap();
    assert_eq!(borrower.id, JobId::new(&id));
    assert!(borrower.tests_pool.as_ref().unwrap().lent);
    let mut launch = borrower.clone();
    lend_reclaim::stage_start(&mut coordinator, &mut launch);
    started(&mut coordinator, &id, &borrower);
    assert!(
        coordinator.state.jobs[&id]
            .admitted
            .as_ref()
            .unwrap()
            .pool_lent
    );
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.phase = wrq_runner::Phase::Running;
    job.admitted.as_mut().unwrap().pool_lent = false; // record saved by an older runner
    assert!(coordinator.state.restore_pool_allocations());
    assert!(
        coordinator.state.jobs[&id]
            .admitted
            .as_ref()
            .unwrap()
            .pool_lent
    );
    let placement = |coordinator: &Coordinator<SqliteStore>| {
        let job = &coordinator.state.jobs[&id];
        crate::http_views::job(&coordinator.state, job, "fixture", true).unwrap()["lent_placement"]
            .clone()
    };
    assert_eq!(placement(&coordinator), "pending");
    let engine_path = dir.path().join("engine.sock");
    let engine = wrq_runner::test_http::Server::http_unix(&engine_path).unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("runner"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let attempt_id = coordinator.state.jobs[&id].attempt_id();
    let launch_ids = &launch.tests_pool.as_ref().unwrap().ids;
    assert_eq!(launch_ids, &[0, 1]);
    runner
        .start_container_api_proxy(&attempt_id, &engine_path, launch_ids)
        .unwrap();
    // Simulate a task created by the filtering socket, with no Forgejo discovery labels.
    let owner = format!("wrq.ci.task-owner={}/{attempt_id}", runner.instance());
    let task = fake.docker(&["create", "--label", &owner, "alpine:3.20", "sleep", "600"]);
    assert_eq!(task.code, 0);
    let task = task.text();
    let task = task.trim();
    fake.set_restart_policy(
        task,
        serde_json::json!({"Name":"no", "MaximumRetryCount":0}),
    );
    assert_eq!(
        fake.docker(&["update", "--cpuset-cpus", "0,1", task]).code,
        0
    );
    let task_cpuset = || {
        let reply = fake.docker(&["inspect", task]);
        assert_eq!(reply.code, 0);
        let value: serde_json::Value = serde_json::from_str(&reply.text()).unwrap();
        value[0]["HostConfig"]["CpusetCpus"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    assert_eq!(task_cpuset(), "0,1");
    std::thread::scope(|scope| {
        scope.spawn(|| apply_ci_engine_update(&engine, &fake, task));
        grow(&mut coordinator, &mut |job, set| {
            lend_reclaim::move_job(&runner, job, set, true)
        });
    });
    assert_eq!(task_cpuset(), "8,9,10,11");
    assert_eq!(placement(&coordinator), "lent");
    let mut legacy = coordinator.state.jobs[&id].clone();
    legacy.lent_move = None;
    assert_eq!(
        legacy.lent_placement(&coordinator.state.ledger),
        Some("unknown")
    );

    coordinator
        .place_ci_jobs(&waiting(&["next"]), 6, FORGET_AFTER_MS)
        .unwrap();
    let next = JobId::new(ci_job_id("next"));
    config.lend_ci_as_pool = false;
    coordinator.state.ledger.reload(config);
    let mut without_borrower = coordinator.state.ledger.clone();
    assert!(without_borrower.finish(&borrower.id));
    assert!(without_borrower.admit_matching(|id| id == &next).is_none());

    let model = crate::coordinator_tests::tla_submission();
    let model_id = JobId::new(&model.id);
    crate::fixtures::submit(&mut coordinator, model, 7).unwrap();
    assert!(coordinator
        .state
        .ledger
        .clone()
        .admit_matching(|id| id == &model_id)
        .is_none());
    coordinator.save_when_due(true, 7).unwrap();
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut |_, _| {
        anyhow::bail!("CI move deferred")
    })
    .is_none());
    assert_eq!(task_cpuset(), "8,9,10,11");
    assert_eq!(placement(&coordinator), "unknown");
    let published = coordinator.state.jobs[&id].clone();
    let ledger = coordinator.state.ledger.clone();
    let mut recovered = None;
    let admission = std::thread::scope(|scope| {
        scope.spawn(|| apply_ci_engine_update(&engine, &fake, task));
        lend_reclaim::reclaim(&mut coordinator, &mut |job, set| {
            assert_eq!(job.id, id);
            assert_eq!(published.lent_placement(&ledger), Some("unknown"));
            lend_reclaim::move_job(&runner, job, set, false)?;
            // The engine has moved the task, but the saved job still holds the loan
            // and its last confirmed move names TLA CPUs.
            assert_eq!(task_cpuset(), "0,1");
            let restarted = Coordinator::open(
                SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
                dir.path().into(),
                ledger.config().clone(),
                120_000,
            )
            .unwrap();
            assert!(
                restarted.state.jobs[&id]
                    .admitted
                    .as_ref()
                    .unwrap()
                    .pool_lent
            );
            assert_eq!(
                restarted.state.jobs[&id]
                    .lent_move
                    .as_ref()
                    .unwrap()
                    .cpu_ids,
                [8, 9, 10, 11]
            );
            assert_eq!(placement(&restarted), "unknown");
            recovered = Some(restarted);
            Ok(())
        })
    });
    assert_eq!(admission.unwrap().id, model_id);
    let job = &coordinator.state.jobs[&id];
    assert!(!job.admitted.as_ref().unwrap().pool_lent);
    let view = crate::http_views::job(&coordinator.state, job, "fixture", true).unwrap();
    assert!(view.get("pool_lent").is_none());
    assert_eq!(view["lent_move"]["cpu_ids"], serde_json::json!([0, 1]));
    assert!(view["lent_move"]["at_ms"].as_u64().unwrap() > 0);
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut unused).is_none());
    assert!(!grow(&mut coordinator, &mut unused));
    // Exercise the restart path separately, without the in-memory reclaim result.
    drop(coordinator);
    let mut recovered = recovered.unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| apply_ci_engine_update(&engine, &fake, task));
        grow(&mut recovered, &mut |job, set| {
            lend_reclaim::move_job(&runner, job, set, true)
        });
    });
    assert_eq!(task_cpuset(), "8,9,10,11");
    assert_eq!(placement(&recovered), "lent");
    assert_eq!(fake.docker(&["rm", "--force", task]).code, 0);
}

// Apply the real socket request to Fake Docker's inspectable container state.
fn apply_ci_engine_update(
    engine: &wrq_runner::test_http::Server,
    fake: &wrq_runner::MockEngine,
    task: &str,
) {
    let mut request = engine
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap()
        .expect("runner did not send the task cpuset update");
    assert_eq!(request.method(), &wrq_runner::test_http::Method::Post);
    assert_eq!(request.url(), format!("/containers/{task}/update"));
    let body: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
    let cpuset = body["CpusetCpus"].as_str().unwrap();
    assert_eq!(
        fake.docker(&["update", "--cpuset-cpus", cpuset, task]).code,
        0
    );
    request
        .respond(wrq_runner::test_http::Response::from_string("{}"))
        .unwrap();
}

#[test]
fn reclaim_does_not_move_a_legacy_ci_job_off_its_reserved_ids() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = legacy_lent_ci(dir.path());
    let runner = wrq_runner::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut |job, set| {
        lend_reclaim::move_job(&runner, job, set, false)
    })
    .is_none());
    let reason = coordinator.state.ledger.waiting_reason(&model).unwrap();
    assert!(reason.contains("legacy CI admission"), "{reason}");
    assert!(fake.calls().is_empty());
}

#[test]
fn reclaim_still_applies_after_the_switch_is_turned_off() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), false);
    let mut config = coordinator.state.ledger.config().clone();
    config.lend_tla_as_pool = false;
    coordinator.state.ledger.reload(config);
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
    assert_eq!(host["lent_pool"]["jobs"][0]["id"], "job-3");
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-4").unwrap(),
        3000,
    )
    .unwrap();
    // No new borrower goes onto TLA ids, but the running one still moves for the model job.
    assert!(coordinator.state.ledger.clone().admit_next().is_none());
    let admission = lend_reclaim::reclaim(&mut coordinator, &mut |_, _| Ok(())).unwrap();
    assert_eq!(admission.id, model);
}

fn grow(coordinator: &mut Coordinator<SqliteStore>, mover: lend_reclaim::Mover) -> bool {
    lend_reclaim::grow(coordinator, 1, mover).unwrap()
}

fn growth_after_model_exit(
    layout: (Option<&str>, Option<&str>),
    policy: wrq_core::CpuPolicy,
    expected: &[u32],
) -> (tempfile::TempDir, Coordinator<SqliteStore>) {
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

    let model = crate::coordinator_tests::tla_submission();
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

#[test]
fn lent_growth_leaves_ineligible_efficiency_ids_idle() {
    growth_after_model_exit(
        (Some("0,1,10,11"), Some("8,9")),
        wrq_core::CpuPolicy::RequirePerformance,
        &[10, 11],
    );
}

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
        since_ms,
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
        now,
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
