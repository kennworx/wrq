// r[verify sched.ci-freeze-cap]
#[test]
fn legacy_ci_freeze_cap_survives_adding_a_second_forge() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = remote_pool(dir.path());
    let mut alpha = crate::forgejo_ci_tests::host("http://alpha.invalid", "/fixture", "/cfg")
        .only_forgejo()
        .unwrap()
        .clone();
    alpha.freeze_cap_secs = 30.try_into().unwrap();
    let job = c.state.jobs.get_mut("newest").unwrap();
    assert!(
        job.forgejo.is_none(),
        "a legacy job has no recorded forge name"
    );
    job.ci = Some(
        crate::forgejo_job::ci_job_request(
            "handle",
            "owner/repo",
            crate::forgejo_job::CiProfile::DEFAULT,
            &alpha,
        )
        .unwrap(),
    );
    job.ci_freeze_ready = true;
    let ledger = owner_ledger(&mut c);
    let mut config = ledger.config().clone();
    config.forges.insert(
        "alpha".into(),
        wrq_core::ForgeConfig::Forgejo(alpha.clone()),
    );
    ledger.reload(config.clone());
    c.state.assign_legacy_ci();
    assert_eq!(c.state.legacy_ci.name(), Some("alpha"));
    let now = 300_000;
    set_load(owner_ledger(&mut c), 95.0, now);
    assert!(refresh(&mut c, now));
    assert!(c.state.jobs["newest"].frozen);

    alpha.freeze_cap_secs = 5.try_into().unwrap();
    config
        .forges
        .insert("beta".into(), wrq_core::ForgeConfig::Forgejo(alpha));
    owner_ledger(&mut c).reload(config);
    let mut attempt = crate::level_facts_tests::attempt_after("newest", 0, &[]);
    attempt.host = "0".into();
    attempt.frozen = true;
    for elapsed in [29_999, 30_000] {
        attempt.overload_freeze.observed_elapsed_ms = Some(elapsed);
        let reply = crate::runner_transport::RunnerReply {
            host: Some("0".into()),
            instance: Some("owner".into()),
            attempt: Some(attempt.clone()),
            ..Default::default()
        };
        crate::pool_service::settle_task(&mut c, "newest", Ok(reply), now).unwrap();
        refresh(&mut c, now);
        assert_eq!(
            c.state.jobs["newest"].frozen,
            elapsed < 30_000,
            "elapsed {elapsed}"
        );
    }
    assert!(c.state.jobs["newest"].ci_freeze_cap_reached);
}

// r[verify sched.ci-freeze-cap]
#[test]
fn pool_ci_load_freeze_ignores_wall_clock_offset() {
    for (runner_since, setting, cap_ms, named) in [
        (120_000, "", 120_000, false),
        (480_000, "", 120_000, false),
        (480_000, "freeze_cap='30s'\n", 30_000, false),
        (480_000, "freeze_cap='30s'\n", 30_000, true),
    ] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut c = remote_pool(dir.path());
        let host = example_toml();
        let mut forgejo = forgejo_config();
        forgejo.registration_secret = named.then(|| "card".into());
        let job = c.state.jobs.get_mut("newest").unwrap();
        job.forgejo_job_named = true;
        job.ci = Some(ci_request(&forgejo));
        let now = 300_000;
        c.state.jobs.get_mut("older").unwrap().job_file =
            fixtures::container_submission("older").unwrap().job_file;
        set_load(owner_ledger(&mut c), 95.0, now);
        assert!(!refresh(&mut c, now));
        assert!(!c.state.jobs["newest"].frozen);
        install_freeze_cap(&mut c, &host, setting, named);
        c.state.jobs.get_mut("newest").unwrap().ci_freeze_ready = true;
        assert!(refresh(&mut c, now));
        assert!(c.state.jobs["newest"].frozen);
        let mut attempt = crate::level_facts_tests::attempt_after("newest", 0, &[]);
        attempt.host = "0".into();
        attempt.frozen = true;
        attempt.overload_freeze.since_ms = Some(runner_since);
        for elapsed in [0, cap_ms - 1, cap_ms] {
            attempt.overload_freeze.observed_elapsed_ms = Some(elapsed);
            let reply = crate::runner_transport::RunnerReply {
                host: Some("0".into()),
                instance: Some("owner".into()),
                attempt: Some(attempt.clone()),
                ..Default::default()
            };
            let wire = serde_json::to_vec(&reply).unwrap();
            crate::pool_service::settle_task(
                &mut c,
                "newest",
                Ok(serde_json::from_slice(&wire).unwrap()),
                now,
            )
            .unwrap();
            refresh(&mut c, now);
            assert_eq!(
                c.state.jobs["newest"].frozen,
                elapsed < cap_ms,
                "runner since {runner_since}, elapsed {elapsed}"
            );
        }
        let job = &c.state.jobs["newest"];
        let view = crate::http_views::job_at(&c.state, job, "0", true, now).unwrap();
        assert!(view["note"]
            .as_str()
            .unwrap()
            .contains(&format!("CI load freeze limited to {} s", cap_ms / 1000)));
        assert_eq!(
            crate::pool_service::poll_request(&c, job).unwrap().verb,
            crate::runner_transport::LOAD_THAW
        );

        attempt.frozen = false;
        attempt.overload_freeze.since_ms = None;
        attempt.overload_freeze.total_ms = cap_ms;
        let reply = crate::runner_transport::RunnerReply {
            host: Some("0".into()),
            instance: Some("owner".into()),
            attempt: Some(attempt),
            ..Default::default()
        };
        crate::pool_service::settle_task(&mut c, "newest", Ok(reply), now + 1).unwrap();
        assert!(refresh(&mut c, now + 1));
        assert!(!owner_ledger(&mut c).is_frozen(&JobId::new("newest")));
        let settings = if named { "-settings" } else { "0" };
        let ledger = &mut c
            .state
            .pool
            .as_mut()
            .unwrap()
            .hosts
            .get_mut(settings)
            .unwrap()
            .ledger;
        let mut config = ledger.config().clone();
        config.forgejo_mut("forgejo").unwrap().freeze_cap_secs = 240.try_into().unwrap();
        ledger.reload(config);
        let ledger = owner_ledger(&mut c);
        set_load(ledger, 95.0, now + 2);
        assert!(ledger.load_freeze_sample(now + 2).is_some());
        refresh(&mut c, now + 2);
        assert!(
            !c.state.jobs["newest"].frozen,
            "cap exhaustion survives reload"
        );
    }
}

fn ci_request(forge: &wrq_core::ForgejoConfig) -> crate::forgejo_job::CiJobRequest {
    crate::forgejo_job::ci_job_request(
        "handle",
        "owner/repo",
        crate::forgejo_job::CiProfile {
            cpus: 1,
            memory_mib: 128,
        },
        forge,
    )
    .unwrap()
}

fn install_freeze_cap(
    c: &mut crate::Manager<crate::SqliteStore>,
    host: &str,
    setting: &str,
    named: bool,
) {
    let ledger = owner_ledger(c);
    let mut config = ledger.config().clone();
    let host = host.replace("[forges.forgejo]", &format!("[forges.forgejo]\n{setting}"));
    config.forges = HostConfig::parse(&host).unwrap().forges;
    if named {
        let pool = c.state.pool.as_mut().unwrap();
        let mut settings = pool.hosts["0"].clone();
        settings.name = "-settings".into();
        settings.ledger = wrq_core::Ledger::new(config);
        pool.hosts.insert(settings.name.clone(), settings);
        c.state.assign_legacy_ci();
    } else {
        ledger.reload(config);
    }
}
