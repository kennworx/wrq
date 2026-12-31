// r[verify sched.load-confirm]
#[test]
fn load_freeze_confirms_one_thaw_before_rechecking_load() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = running_pool(dir.path());
    for (id, at) in [("newest", 6000), ("older", 7000)] {
        set_load(&mut c.state.ledger, 95.0, at);
        assert!(refresh(&mut c, at));
        assert_eq!(c.state.jobs[id].next_step(), Step::Freeze(true));
        let mut obs = crate::level_facts_tests::attempt_after(id, 0, &[]);
        obs.frozen = true;
        c.observed(id, Ok(obs), false).unwrap();
        assert!(refresh(&mut c, at + 1));
    }
    set_load(&mut c.state.ledger, 25.0, 8000);
    assert!(refresh(&mut c, 8000));
    assert_eq!(c.state.jobs["older"].next_step(), Step::Freeze(false));
    let obs = crate::level_facts_tests::attempt_after("older", 0, &[]);
    c.observed("older", Ok(obs), false).unwrap();
    assert!(refresh(&mut c, 8001));
    assert!(
        c.state.jobs["newest"].frozen,
        "cannot thaw on the same sample"
    );
    set_load(&mut c.state.ledger, 76.0, 9000);
    assert!(!refresh(&mut c, 9000));
    set_load(&mut c.state.ledger, 75.0, 10_000);
    assert!(refresh(&mut c, 10_000));
    assert_eq!(c.state.jobs["newest"].next_step(), Step::Freeze(false));
}

#[test]
fn idle_trap_thaws_without_burst_headroom_and_admits_to_lent_pool() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = make_pool(
        dir.path(),
        16,
        &[("job-1", 1), ("baseline", 11), ("dtest", 8)],
    );
    let frozen = JobId::new("dtest");
    c.state.ledger.freeze_by_load(&frozen, 96.1, None, 10_000);
    c.state.jobs.get_mut("dtest").unwrap().frozen = true;
    let mut obs = crate::level_facts_tests::attempt_after("dtest", 0, &[]);
    obs.frozen = true;
    obs.overload_freeze.since_ms = Some(10_000);
    c.observed("dtest", Ok(obs.clone()), false).unwrap();
    assert!(refresh(&mut c, 10_001));

    let config = HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[16,17,18,19,20,21,22,23,24,25,26,27]\ngeneral=[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true\nwarmup='0s'\n").unwrap();
    c.state.ledger.reload(config);
    let mut submission = fixtures::container_submission("waiting").unwrap();
    submission.job_file = submission.job_file.replace("cpus=1", "cpus=8");
    fixtures::submit(&mut c, submission, 51_000).unwrap();
    let ledger = &mut c.state.ledger;
    ledger.observe_load_demand(
        [("job-1", 1_000), ("baseline", 11_000), ("dtest", 8_000)]
            .map(|(id, cpus)| (JobId::new(id), (500, cpus)))
            .into(),
    );
    stamp_load(ledger, 51_000);
    ledger.observe_cpu_loads(
        (0..28)
            .map(|cpu| (cpu, if cpu < 16 { [13.5, 20.0] } else { [0.3, 0.6] }))
            .collect(),
        51_000,
    );
    let mut before_thaw = ledger.clone();
    let waiting = ledger
        .waiting_reason(&JobId::new("waiting"))
        .unwrap_or_default();
    assert!(!waiting.contains("frozen"), "{waiting}");
    let view =
        crate::http_views::job_at(&c.state, &c.state.jobs["dtest"], "local", true, 51_000).unwrap();
    assert!(view["note"]
        .as_str()
        .unwrap()
        .contains("load hold 41 s; thaws at avg10 75%, now 13.5%"));
    let stale =
        crate::http_views::job_at(&c.state, &c.state.jobs["dtest"], "local", true, 56_001).unwrap();
    assert!(stale["note"]
        .as_str()
        .unwrap()
        .contains("waiting for a fresh reading"));
    let mut too_large = fixtures::container_submission("tests-only").unwrap();
    too_large.job_file = too_large.job_file.replace("cpus=1", "cpus=13");
    fixtures::submit(&mut c, too_large, 51_000).unwrap();
    let reason = c
        .state
        .ledger
        .waiting_reason(&JobId::new("tests-only"))
        .unwrap();
    assert!(
        reason.contains("load hold 41 s; thaws at avg10 75%, now 13.5%"),
        "{reason}"
    );
    assert!(
        reason.contains("needs 13, best pool has 12.8 CPUs (tests pool)"),
        "{reason}"
    );
    assert!(
        reason.contains("lent pool: only 12 eligible CPU IDs"),
        "{reason}"
    );
    assert!(
        refresh(&mut c, 51_000),
        "13.5% avg10 must request thaw on this pass"
    );
    assert_eq!(c.state.jobs["dtest"].next_step(), Step::Freeze(false));
    assert!(
        c.state.ledger.is_frozen(&frozen),
        "tests CPUs stay fenced until acknowledgement"
    );
    for ledger in [&mut before_thaw, &mut c.state.ledger] {
        let admission = ledger
            .admit_next()
            .expect("idle lent pool can admit independently");
        assert_eq!(admission.id, JobId::new("waiting"));
        assert!(admission.tests_pool.unwrap().lent);
    }
    for at in [51_000, 56_001] {
        c.state.ledger.update_load_brake(at);
        let view =
            crate::http_views::job_at(&c.state, &c.state.jobs["dtest"], "local", true, at).unwrap();
        let note = view["note"].as_str().unwrap();
        let reason = c
            .state
            .ledger
            .waiting_reason(&JobId::new("tests-only"))
            .unwrap();
        for text in [note, &reason] {
            assert!(text.contains("awaiting runner thaw confirmation"), "{text}");
            assert!(!text.contains("thaws at avg10"), "{text}");
        }
    }
    obs.frozen = false;
    c.observed("dtest", Ok(obs), false).unwrap();
    assert!(refresh(&mut c, 56_002));
    assert!(!c.state.ledger.is_frozen(&frozen));
}

#[test]
fn load_freeze_replays_the_reported_pool_saturation() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = make_pool(
        dir.path(),
        16,
        &[("job-1", 1), ("baseline", 11), ("older", 12)],
    );
    let mut submission = fixtures::container_submission("newest").unwrap();
    c.state.jobs.get_mut("older").unwrap().job_file += "\nfreeze=true\n";
    submission.job_file = submission.job_file.replace("cpus=1", "cpus=4") + "\nfreeze=true\n";
    fixtures::submit(&mut c, submission, 40_000).unwrap();
    c.state.ledger.observe_load_demand(
        [
            ("baseline", (500, 11_000)),
            ("older", (500, 12_000)),
            ("newest", (500, 4_000)),
        ]
        .map(|(name, demand)| (JobId::new(name), demand))
        .into(),
    );
    for (at, avg10, avg60, expected) in [
        (50_000, 56.0, 51.0, None),         // 11:15
        (100_000, 87.0, 59.0, None),        // 11:16
        (160_000, 99.5, 94.6, Some(true)),  // 11:17: saturation freezes newest
        (220_000, 63.0, 87.7, Some(false)), // 11:18: avg10 recovers before avg60
        (280_000, 98.0, 83.6, Some(true)),  // 11:19: fresh overload can freeze again
    ] {
        stamp_load(&mut c.state.ledger, at);
        c.state
            .ledger
            .observe_cpu_loads((0..16).map(|id| (id, [avg10, avg60])).collect(), at);
        if at == 50_000 {
            let admission = c.state.ledger.admit_next().unwrap();
            assert_eq!(admission.id, JobId::new("newest"));
            let job = c.state.jobs.get_mut("newest").unwrap();
            job.phase = Phase::Running;
            job.record_admission(&admission, None, None);
            let mut attempt = crate::level_facts_tests::attempt_after("newest", 0, &[]);
            attempt.started_ms = at;
            c.observed("newest", Ok(attempt), false).unwrap();
        }
        if at == 220_000 {
            assert!(c.state.jobs["newest"].frozen);
            c.state.ledger.observe_load_profile(
                JobId::new("older"),
                "older".into(),
                Some(5000),
                None,
                Some(12_000),
            );
        }
        assert_eq!(refresh(&mut c, at), expected.is_some(), "avg10 {avg10}%");
        if let Some(freeze) = expected {
            assert_eq!(c.state.jobs["newest"].next_step(), Step::Freeze(freeze));
            let mut obs = crate::level_facts_tests::attempt_after("newest", 0, &[]);
            obs.frozen = freeze;
            c.observed("newest", Ok(obs), false).unwrap();
            assert!(refresh(&mut c, at + 1));
        }
    }
    assert!(!c.state.jobs["baseline"].frozen);
    assert!(!c.state.jobs["job-1"].frozen);
}

fn set_load(ledger: &mut wrq_core::Ledger, pct: f64, at: u64) {
    stamp_load(ledger, at);
    let ids = ledger.config().tests_pool().unwrap().cpus.clone();
    ledger.observe_cpu_loads(ids.into_iter().map(|id| (id, [pct, 25.0])).collect(), at);
}

fn stamp_load(ledger: &mut wrq_core::Ledger, at: u64) {
    static BASE: std::sync::LazyLock<std::time::Instant> =
        std::sync::LazyLock::new(std::time::Instant::now);
    ledger.note_load_sample_end(Some(*BASE + std::time::Duration::from_millis(at)));
}

fn config(enabled: bool) -> HostConfig {
    HostConfig::parse(&format!("freeze_on_overload={enabled}\n[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_history]\ncpu=true\n")).unwrap()
}

// r[verify sched.freeze-accounting]
// r[verify sched.freeze-opt-in]
#[test]
fn overload_freeze_retries_blocks_admission_and_counts_confirmation() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = fixtures::basic(dir.path()).unwrap();
    c.state.ledger.reload(config(true));
    for id in ["job-2", "job-3"] {
        fixtures::submit(&mut c, fixtures::container_submission(id).unwrap(), 2000).unwrap();
    }
    for (id, started_ms) in [("job-1", 1), ("job-2", 2)] {
        c.state.ledger.observe_counted_cpu(&JobId::new(id), 0);
        let a = c.state.ledger.admit_next().unwrap();
        assert_eq!(a.id, JobId::new(id));
        let job = c.state.jobs.get_mut(id).unwrap();
        job.phase = Phase::Running;
        job.record_admission(&a, None, None);
        let mut attempt = crate::level_facts_tests::attempt_after(id, 0, &[]);
        attempt.started_ms = started_ms;
        attempt.usage.samples = (1..=3)
            .map(|i| wrq_runner::WireSample {
                container_id: id.into(),
                job_id: id.into(),
                ts_ms: i * 10_000,
                interval_ms: Some(10_000),
                cpu_usage: 500,
                ..Default::default()
            })
            .collect();
        c.observed(id, Ok(attempt), false).unwrap();
    }
    c.state.ledger.observe_counted_cpu(&JobId::new("job-3"), 0);
    let mem = c.state.ledger.held_memory_mib();
    assert!(!refresh(&mut c, 40_000)); // Only 20 seconds of live readings are in the window.
    assert!(!refresh(&mut c, 30_000)); // Neither job opted in.
    let forgejo = forgejo_config();
    let mut host = config(true);
    host.forges.insert(
        "forgejo".into(),
        wrq_core::ForgeConfig::Forgejo(forgejo.clone()),
    );
    c.state.ledger.reload(host);
    let job = c.state.jobs.get_mut("job-2").unwrap();
    job.forgejo_job_named = true;
    job.ci_freeze_ready = true;
    job.ci = Some(
        crate::forgejo_job::ci_job_request(
            "handle",
            "owner/repo",
            crate::forgejo_job::CiProfile::DEFAULT,
            &forgejo,
        )
        .unwrap(),
    );
    assert!(job.freeze_ready());
    assert!(
        !refresh(&mut c, 30_000),
        "overload freeze must never select a CI job"
    );
    assert!(!c.state.jobs["job-2"].frozen);
    c.state.jobs.get_mut("job-2").unwrap().ci = None;
    c.state.ledger.reload(config(true));
    assert!(!refresh(&mut c, 30_000));
    c.state
        .ledger
        .observe_counted_cpu(&JobId::new("job-2"), 1000);
    c.state
        .ledger
        .observe_counted_cpu(&JobId::new("job-3"), 1000);
    let reason = c.state.ledger.waiting_reason(&JobId::new("job-3")).unwrap();
    assert!(
        reason.contains("pool saturated, no freeze-ready job"),
        "{reason}"
    );
    c.state.ledger.observe_counted_cpu(&JobId::new("job-2"), 0);
    c.state.ledger.observe_counted_cpu(&JobId::new("job-3"), 0);
    c.state.jobs.get_mut("job-2").unwrap().job_file += "\nfreeze=true\n";
    assert!(refresh(&mut c, 30_000));
    assert_eq!(c.state.jobs["job-2"].next_step(), Step::Freeze(true));
    assert_eq!(c.state.ledger.held_memory_mib(), mem);
    assert_eq!(c.state.ledger.freezes(), 0);
    assert!(c.state.ledger.admit_next().is_none());
    c.observed("job-2", Err(anyhow::anyhow!("pause failed")), false)
        .unwrap();
    assert!(!refresh(&mut c, 30_000));
    assert_eq!(c.state.jobs["job-2"].next_step(), Step::Freeze(true));
    let mut attempt = crate::level_facts_tests::attempt_after("job-2", 0, &[]);
    attempt.frozen = true;
    c.observed("job-2", Ok(attempt.clone()), false).unwrap();
    assert!(refresh(&mut c, 30_000));
    assert_eq!(c.state.ledger.freezes(), 1);
    let allocation = crate::allocation_snapshot::capture(&c.state, "local", 30_000);
    assert_eq!(allocation[0].pool.as_ref().unwrap().freezes, 1);
    assert!(!refresh(&mut c, 30_000));
    c.state.ledger.reload(config(false));
    assert!(refresh(&mut c, 30_000));
    assert_eq!(c.state.jobs["job-2"].next_step(), Step::Freeze(false));
    assert!(c.state.ledger.admit_next().is_none());
    attempt.frozen = false;
    c.observed("job-2", Ok(attempt), false).unwrap();
    assert!(refresh(&mut c, 30_000));
    assert!(!c.state.ledger.is_frozen(&JobId::new("job-2")));
    assert_eq!(c.state.ledger.freezes(), 1);
    assert_eq!(c.state.ledger.admit_next().unwrap().id, JobId::new("job-3"));
}

#[test]
fn load_freeze_skips_orphaned_running_entries_without_panicking() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = running_pool(dir.path());
    assert!(c.state.ledger.load_freeze_candidate(|_| true).is_some());
    let orphan = c.state.ledger.running()[0].id.clone();
    // Drop all job records so the overbooked ledger entries are orphaned (e.g., steal placeholders).
    c.state.jobs.clear();

    // Feed high load sample above hold_pressure_pct.
    set_load(&mut c.state.ledger, 95.0, 60_000);
    assert!(c.state.ledger.load_freeze_sample(60_000).is_some());
    // Must not panic and must not falsely freeze an orphaned entry.
    assert!(!refresh(&mut c, 60_000));

    // Even if a load-frozen entry is missing from jobs, reconcile_load stays pending and quiet.
    c.state.ledger.freeze_by_load(&orphan, 95.0, None, 60_000);
    assert!(!refresh(&mut c, 60_000));
}
