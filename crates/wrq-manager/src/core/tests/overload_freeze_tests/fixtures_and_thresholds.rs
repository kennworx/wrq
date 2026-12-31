fn remote_pool(path: &std::path::Path) -> crate::Manager<crate::store::SqliteStore> {
    let mut c = running_pool(path);
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    pool.hosts.get_mut("0").unwrap().ledger = c.state.ledger.clone();
    for job in c.state.jobs.values_mut() {
        set_runner(job, "0");
    }
    c.state.pool = Some(pool);
    c
}

fn set_runner(job: &mut crate::Job, host: &str) {
    job.host = Some(host.into());
    job.attempt.as_mut().unwrap().runner_instance = Some("owner".into());
}

fn owner_ledger(c: &mut crate::Manager<crate::store::SqliteStore>) -> &mut wrq_core::Ledger {
    &mut c
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger
}

fn running_pool(path: &std::path::Path) -> crate::Manager<crate::store::SqliteStore> {
    let mut c = make_pool(path, 8, &[("job-1", 1), ("older", 8), ("newest", 1)]);
    for id in ["older", "newest"] {
        c.state.jobs.get_mut(id).unwrap().job_file += "\nfreeze=true\n";
    }
    c
}

fn example_toml() -> &'static str {
    include_str!("../../../../../../examples/mgr-host/host.toml")
}

pub(crate) fn forgejo_config() -> wrq_core::ForgejoConfig {
    HostConfig::parse(example_toml())
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone()
}

fn make_pool(
    path: &std::path::Path,
    size: u32,
    jobs: &[(&str, u32)],
) -> crate::Manager<crate::store::SqliteStore> {
    let mut c = fixtures::basic(path).unwrap();
    let ids: Vec<_> = (0..size).collect();
    let config = HostConfig::parse(&format!("[cpus]\ntla=[]\ngeneral={ids:?}\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true\nsettle='0s'\nramp_max='1s'\nwarmup='0s'\n")).unwrap();
    // Seed the incident's existing declarations, without fabricating measured CPU
    // outside the fixture's zero-busy admission samples.
    let mut intake = config.clone();
    intake.admit_by_load.target_load_pct = 100;
    c.state.ledger.reload(intake);
    for (index, &(id, cpus)) in jobs.iter().enumerate() {
        let at = 1000 + 16_000 * u64::try_from(index).unwrap();
        if id != "job-1" {
            let mut submission = fixtures::container_submission(id).unwrap();
            submission.job_file = submission
                .job_file
                .replace("cpus=1", &format!("cpus={cpus}"));
            fixtures::submit(&mut c, submission, at).unwrap();
        }
        let ledger = &mut c.state.ledger;
        ledger.observe_cpu_loads(ids.iter().map(|&cpu| (cpu, [0.0; 2])).collect(), at);
        let admission = ledger.admit_next().unwrap();
        assert_eq!(admission.id, JobId::new(id));
        assert!(ledger.confirm_pool_start(&JobId::new(id), at));
        let job = c.state.jobs.get_mut(id).unwrap();
        job.phase = Phase::Running;
        job.record_admission(&admission, None, None);
        let mut attempt = crate::level_facts_tests::attempt_after(id, 0, &[]);
        attempt.started_ms = at;
        c.observed(id, Ok(attempt), false).unwrap();
    }
    c.state.ledger.reload(config);
    c
}

#[expect(
    clippy::too_many_lines,
    reason = "single timeline exercises normal thaw and the CI deadline"
)]
fn check_thresholds(mut c: crate::Manager<crate::store::SqliteStore>, config: HostConfig) {
    let mut off = config.clone();
    off.admit_by_load.enabled = false;
    c.state.ledger.reload(off);
    set_load(&mut c.state.ledger, 95.0, 6000);
    assert!(!refresh(&mut c, 6000));
    c.state.ledger.reload(config);
    assert!(refresh(&mut c, 6000));
    assert_eq!(c.state.jobs["newest"].next_step(), Step::Freeze(true));
    assert!(!c.state.jobs["older"].frozen);
    assert!(!c.state.jobs["job-1"].frozen);
    let job = &c.state.jobs["newest"];
    let view = crate::http_views::job_at(&c.state, job, "local", true, 6000).unwrap();
    assert_eq!(view["note"], "tests pool: job frozen by load at avg10 95.0%; load hold 0 s; thaws at avg10 75%, now 95.0%");
    fixtures::submit(
        &mut c,
        fixtures::container_submission("waiting").unwrap(),
        6000,
    )
    .unwrap();
    let waiting = c
        .state
        .ledger
        .waiting_reason(&JobId::new("waiting"))
        .unwrap();
    assert!(
        waiting.contains("thaws at avg10 75%, now 95.0%"),
        "{waiting}"
    );
    let mut attempt = crate::level_facts_tests::attempt_after("newest", 0, &[]);
    attempt.frozen = true;
    c.observed("newest", Ok(attempt.clone()), false).unwrap();
    assert!(refresh(&mut c, 6001));
    c.state
        .ledger
        .observe_cpu_loads((0..8).map(|id| (id, [95.0, 25.0])).collect(), 6002);
    assert!(
        !refresh(&mut c, 6002),
        "rereading one sample is not a new window"
    );
    assert!(!c.state.jobs["older"].frozen);
    let deadline = c.lease_deadlines.deadline("newest", "secret").unwrap();
    let mut renew = crate::Request::new("wait");
    renew.id = Some("newest".into());
    renew.lease = Some("secret".into());
    c.handle_at(
        &renew,
        deadline.saturating_sub(std::time::Duration::from_millis(1)),
    )
    .unwrap();
    assert!(c.lease_deadlines.deadline("newest", "secret").unwrap() > deadline);
    assert!(c.state.jobs["newest"].frozen);
    set_load(&mut c.state.ledger, 76.0, 7000);
    assert!(!refresh(&mut c, 7000));
    c.state
        .ledger
        .observe_load_demand([(JobId::new("newest"), (500, 1000))].into());
    set_load(&mut c.state.ledger, 75.0, 8000);
    assert!(
        refresh(&mut c, 8000),
        "thaw does not wait for burst headroom"
    );
    assert_eq!(c.state.jobs["newest"].next_step(), Step::Freeze(false));
    attempt.frozen = false;
    c.observed("newest", Ok(attempt), false).unwrap();
    assert!(refresh(&mut c, 8001));
    assert!(!c.state.ledger.is_frozen(&JobId::new("newest")));

    let forgejo = forgejo_config();
    let mut config = c.state.ledger.config().clone();
    config.forges.insert(
        "forgejo".into(),
        wrq_core::ForgeConfig::Forgejo(forgejo.clone()),
    );
    c.state.ledger.reload(config);
    let job = c.state.jobs.get_mut("newest").unwrap();
    job.forgejo_job_named = true;
    job.ci_freeze_ready = true;
    job.ci = Some(
        crate::forgejo_job::ci_job_request(
            "handle",
            "owner/repo",
            crate::forgejo_job::CiProfile {
                cpus: 1,
                memory_mib: 128,
            },
            &forgejo,
        )
        .unwrap(),
    );
    set_load(&mut c.state.ledger, 95.0, 9000);
    assert!(refresh(&mut c, 9000));
    let mut attempt = crate::level_facts_tests::attempt_after("newest", 0, &[]);
    attempt.frozen = true;
    attempt.overload_freeze.since_ms = Some(9000);
    c.observed("newest", Ok(attempt), false).unwrap();
    assert!(refresh(&mut c, 9001));
    let view = crate::http_views::job(&c.state, &c.state.jobs["newest"], "local", true).unwrap();
    assert!(view["note"]
        .as_str()
        .unwrap()
        .contains("Forgejo's timeout keeps running"));
    set_load(&mut c.state.ledger, 95.0, 10_000);
    assert!(refresh(&mut c, 10_000));
    assert_eq!(c.state.jobs["older"].next_step(), Step::Freeze(true));
    set_load(&mut c.state.ledger, 95.0, 129_000);
    assert!(refresh(&mut c, 129_000));
    assert_eq!(c.state.jobs["newest"].next_step(), Step::Freeze(false));
    assert_eq!(c.state.jobs["older"].next_step(), Step::Freeze(true));

    let mut disabled = c.state.ledger.config().clone();
    disabled.admit_by_load.enabled = false;
    let older = JobId::new("older");
    assert!(!crate::overload_freeze::withdraw_on_startup(
        &c.state.ledger,
        &older
    ));
    c.state.ledger.reload(disabled);
    assert!(crate::overload_freeze::withdraw_on_startup(
        &c.state.ledger,
        &older
    ));
    assert!(!crate::overload_freeze::withdraw_on_startup(
        &c.state.ledger,
        &JobId::new("job-1")
    ));
    assert!(refresh(&mut c, 129_001));
    let view = crate::http_views::job_at(&c.state, &c.state.jobs["older"], "local", true, 129_001)
        .unwrap();
    assert!(view["note"]
        .as_str()
        .unwrap()
        .contains("awaiting runner thaw confirmation"));
    assert!(crate::overload_freeze::withdraw_on_startup(
        &c.state.ledger,
        &older
    ));
    let mut observation = crate::level_facts_tests::attempt_after("older", 0, &[]);
    c.observed("older", Ok(observation.clone()), false).unwrap();
    assert!(!refresh(&mut c, 129_002));
    assert!(
        c.state.ledger.is_frozen(&older),
        "an unfrozen bit is not a withdrawal acknowledgement"
    );
    assert_eq!(
        crate::overload_freeze::step(&c.state.ledger, &c.state.jobs["older"]),
        Step::Freeze(false)
    );
    observation.unfreeze_ack = true;
    c.observed("older", Ok(observation), false).unwrap();
    assert!(!c.state.ledger.is_frozen(&older));
    assert_eq!(c.state.jobs["newest"].next_step(), Step::Freeze(false));
}
