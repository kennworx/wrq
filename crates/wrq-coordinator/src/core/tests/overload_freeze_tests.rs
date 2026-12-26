use crate::{controls::Step, fixtures, overload_freeze::refresh};
use wrq_core::{HostConfig, JobId};
use wrq_runner::Phase;

#[test]
fn load_freeze_requires_opt_in() {
    for ready in [None, Some("older"), Some("job-1")] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut c = make_pool(dir.path(), 8, &[("job-1", 1), ("older", 8), ("newest", 1)]);
        if let Some(id) = ready {
            c.state.jobs.get_mut(id).unwrap().job_file += "\nfreeze=true\n";
        }
        fixtures::submit(
            &mut c,
            fixtures::container_submission("waiting").unwrap(),
            6000,
        )
        .unwrap();
        set_load(&mut c.state.ledger, 95.0, 6000);
        assert_eq!(refresh(&mut c, 6000), ready.is_some());
        for id in ["job-1", "older", "newest"] {
            let job = &c.state.jobs[id];
            assert_eq!(job.frozen, ready == Some(id), "{id}");
            let view = crate::http_views::job(&c.state, job, "local", true).unwrap();
            assert_eq!(
                view["freeze_ready"].as_bool(),
                (ready == Some(id)).then_some(true)
            );
        }
        if ready.is_none() {
            let reason = c
                .state
                .ledger
                .waiting_reason(&JobId::new("waiting"))
                .unwrap();
            assert!(
                reason.contains("pool saturated, no freeze-ready job"),
                "{reason}"
            );
            let numbers = c
                .state
                .ledger
                .waiting_numbers(&JobId::new("waiting"), &[])
                .unwrap();
            let why = wrq_core::waiting_sentence(&numbers);
            assert!(why.contains("pool saturated, no freeze-ready job"), "{why}");
            assert!(c.state.ledger.admit_next().is_none());
            set_load(&mut c.state.ledger, 5.0, 7000);
            refresh(&mut c, 7000);
            assert!(!c
                .state
                .ledger
                .waiting_reason(&JobId::new("waiting"))
                .unwrap_or_default()
                .contains("no freeze-ready job"));
        }
    }
}

#[test]
fn load_freeze_waits_for_a_new_sample_and_resumes_at_threshold() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let c = running_pool(dir.path());
    let config = c.state.ledger.config().clone();
    check_thresholds(c, config);
}

#[test]
fn load_freeze_uses_the_owning_pool_host_and_waits_for_confirmation() {
    use crate::pool_service::{poll_request, settle_task};
    use crate::runner_transport::{RunnerReply, LOAD_FREEZE, LOAD_THAW};
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = running_pool(dir.path());
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    pool.hosts.get_mut("1").unwrap().ledger = c.state.ledger.clone();
    let peer = pool.hosts.get_mut("0").unwrap();
    peer.ledger = c.state.ledger.clone();
    set_load(&mut peer.ledger, 5.0, 6000);
    // The peer has the same job shapes and CPU IDs, but independent jobs and load.
    for id in ["job-1", "older", "newest"] {
        peer.ledger.finish(&JobId::new(id));
        set_runner(c.state.jobs.get_mut(id).unwrap(), "1");
    }
    c.state.pool = Some(pool);
    let prior = Instant::now();
    let load = |pct, age| RunnerReply {
        host: Some("1".into()),
        cpu_loads: (0..8).map(|id| (id, [pct, pct])).collect(),
        cpu_load_age: Some(Duration::from_millis(age)),
        cpu_load_requested: Some(prior),
        ..Default::default()
    };
    settle_task(&mut c, "%load:1", Ok(load(95.0, 6_000)), 6000).unwrap();
    assert!(
        !refresh(&mut c, 6000),
        "expired load cannot trigger a freeze"
    );
    settle_task(&mut c, "%load:1", Ok(load(95.0, 5)), 6100).unwrap();
    assert!(refresh(&mut c, 6100));
    let request = poll_request(&c, &c.state.jobs["newest"]).unwrap();
    assert_eq!(request.verb, LOAD_FREEZE);
    assert_eq!(request.expected_host.as_deref(), Some("1"));
    assert_eq!(request.freeze_revision, Some(0));
    settle_task(&mut c, "newest", Err(anyhow::anyhow!("reply lost")), 6200).unwrap();
    settle_task(&mut c, "%load:1", Ok(load(96.0, 0)), 6300).unwrap();
    assert!(!refresh(&mut c, 6300));
    assert_eq!(
        c.state.pool.as_ref().unwrap().hosts["1"].ledger.freezes(),
        0
    );
    assert!(!c.state.jobs["older"].frozen);

    let reply = |frozen, revision| {
        let mut attempt = crate::level_facts_tests::attempt_after("newest", 0, &[]);
        attempt.host = "1".into();
        attempt.frozen = frozen;
        attempt.overload_freeze.control_revision = Some(revision);
        RunnerReply {
            host: Some("1".into()),
            instance: Some("owner".into()),
            attempt: Some(attempt),
            ..Default::default()
        }
    };
    let wrong_host = RunnerReply {
        host: Some("0".into()),
        ..reply(true, 1)
    };
    settle_task(&mut c, "newest", Ok(wrong_host), 6350).unwrap();
    assert!(!refresh(&mut c, 6350));
    settle_task(&mut c, "newest", Ok(reply(true, 1)), 6400).unwrap();
    assert!(refresh(&mut c, 6400));
    // Delivered after the acknowledgement, but sampled before it.
    settle_task(&mut c, "%load:1", Ok(load(25.0, 0)), 6500).unwrap();
    assert!(!refresh(&mut c, 6500));
    assert!(c.state.jobs["newest"].frozen);
    let fresh = RunnerReply {
        cpu_load_requested: Some(Instant::now()),
        ..load(25.0, 0)
    };
    settle_task(&mut c, "%load:1", Ok(fresh), 7000).unwrap();
    assert!(refresh(&mut c, 7000));
    let request = poll_request(&c, &c.state.jobs["newest"]).unwrap();
    assert_eq!(request.verb, LOAD_THAW);
    assert_eq!(request.freeze_revision, Some(1));
    let id = JobId::new("newest");
    assert!(c.state.pool.as_ref().unwrap().hosts["1"]
        .ledger
        .is_frozen(&id));
    settle_task(&mut c, "newest", Ok(reply(false, 2)), 7200).unwrap();
    assert!(refresh(&mut c, 7200));
    let pool = c.state.pool.as_ref().unwrap();
    assert!(!pool.hosts["1"].ledger.is_frozen(&id));
    assert_eq!(pool.hosts["1"].ledger.freezes(), 1);
    assert_eq!(pool.hosts["0"].ledger.freezes(), 0);
}

#[test]
fn pool_load_freeze_withdrawal_requires_an_explicit_ack() {
    use crate::pool_service::{poll_request, settle_task};
    use crate::runner_transport::{RunnerReply, LOAD_THAW};

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = running_pool(dir.path());
    let id = JobId::new("newest");
    c.state
        .ledger
        .freeze_by_load(&id, 95.0, Some("owner".into()), 1_000);
    let mut config = c.state.ledger.config().clone();
    config.admit_by_load.enabled = false;
    c.state.ledger.reload(config);
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    pool.hosts.get_mut("0").unwrap().ledger = c.state.ledger.clone();
    for job in c.state.jobs.values_mut() {
        job.host = Some("0".into());
    }
    c.state.pool = Some(pool);
    assert!(refresh(&mut c, 6000));
    let request = poll_request(&c, &c.state.jobs["newest"]).unwrap();
    assert_eq!(request.verb, LOAD_THAW);
    let mut attempt = crate::level_facts_tests::attempt_after("newest", 0, &[]);
    attempt.host = "0".into();
    for ack in [false, true] {
        let reply = RunnerReply {
            host: Some("0".into()),
            instance: Some("owner".into()),
            attempt: Some(attempt.clone()),
            unfreeze_ack: ack,
            ..Default::default()
        };
        // unfreeze_ack travels with the reply, not the persisted attempt snapshot.
        let wire = serde_json::to_vec(&reply).unwrap();
        settle_task(
            &mut c,
            "newest",
            Ok(serde_json::from_slice(&wire).unwrap()),
            6100,
        )
        .unwrap();
        assert_eq!(
            c.state.pool.as_ref().unwrap().hosts["0"]
                .ledger
                .is_frozen(&id),
            !ack
        );
    }
}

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

#[test]
fn pool_ci_load_freeze_ignores_wall_clock_offset() {
    for (runner_since, setting, cap_ms, named) in [
        (120_000, "", 120_000, false),
        (480_000, "", 120_000, false),
        (480_000, "freeze_cap_secs=30\n", 30_000, false),
        (480_000, "freeze_cap_secs=30\n", 30_000, true),
    ] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut c = remote_pool(dir.path());
        let host = pve_toml();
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
    c: &mut crate::Coordinator<crate::SqliteStore>,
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

#[test]
fn pool_load_freeze_hold_outlives_host_loss_until_cleanup() {
    check_lost_load_hold(false);
}

#[test]
fn pool_load_freeze_hold_accepts_snapshotless_recovery_proof() {
    check_lost_load_hold(true);
}

fn check_lost_load_hold(snapshotless: bool) {
    use crate::{
        pool_service::settle_task,
        runner_transport::{RunnerFault, RunnerReply},
    };
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = remote_pool(dir.path());
    let id = JobId::new("newest");
    c.host_answered("0", 0);
    set_load(owner_ledger(&mut c), 95.0, 6000);
    assert!(refresh(&mut c, 6000));
    c.contact_tick(31_000).unwrap();
    c.contact_tick(631_000).unwrap();
    assert!(c.ended_host_lost("newest"));
    assert!(owner_ledger(&mut c).is_frozen(&id));
    let pool = c.state.pool.clone().unwrap();
    drop(c);
    let mut c = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    assert!(crate::pool_service::retention_targets(&c).contains(&"newest".into()));
    c.state.forget_ended_beyond(0, None);
    assert!(c.ended_host_lost("newest"));
    let inventory = RunnerReply {
        host: Some("0".into()),
        ..Default::default()
    };
    settle_task(&mut c, "@0", Ok(inventory), 632_000).unwrap();
    assert!(!c.state.pool.as_ref().unwrap().hosts["0"].available);
    fixtures::submit(
        &mut c,
        fixtures::container_submission("waiting").unwrap(),
        632_000,
    )
    .unwrap();
    set_load(owner_ledger(&mut c), 5.0, 632_000);
    assert!(c
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .is_none());
    let mut attempt = crate::level_facts_tests::attempt_after("newest", 0, &[]);
    attempt.host = "0".into();
    for (host, phase, cleaned, release) in [
        ("0", Phase::Running, false, false),
        ("0", Phase::Ended, false, false),
        ("1", Phase::Ended, true, false),
        ("0", Phase::Ended, !snapshotless, !snapshotless),
    ] {
        attempt.phase = phase;
        attempt.cleaned = cleaned;
        let reply = RunnerReply {
            host: Some(host.into()),
            instance: Some("owner".into()),
            attempt: Some(attempt.clone()),
            // Even an explicit control acknowledgement is not evidence of cleanup.
            unfreeze_ack: true,
            ..Default::default()
        };
        settle_task(&mut c, "~newest", Ok(reply), 632_001).unwrap();
        assert_eq!(owner_ledger(&mut c).is_frozen(&id), !release);
        assert!(c.ended_host_lost("newest"));
    }
    if snapshotless {
        for (key, host, instance, safe_to_release, release) in [
            ("~newest", "0", Some("owner"), false, false),
            ("~newest", "1", Some("owner"), true, false),
            ("newest", "0", Some("owner"), true, false),
            ("~newest", "0", None, true, false),
            ("~newest", "0", Some("replacement"), true, false),
            ("~newest", "0", Some("owner"), true, true),
        ] {
            let fault = RunnerFault {
                message: "attempt state unavailable".into(),
                host: Some(host.into()),
                instance: instance.map(str::to_owned),
                safe_to_release,
                start_refused: false,
                engine_stalled_secs: None,
            };
            settle_task(&mut c, key, Err(fault.into()), 632_002).unwrap();
            assert_eq!(
                owner_ledger(&mut c).is_frozen(&id),
                !release,
                "{key} from {host}, safe={safe_to_release}"
            );
            assert!(c.ended_host_lost("newest"));
        }
    }
    // The two other expired pool members also need exact cleanup proof.
    for id in ["job-1", "older"] {
        let mut attempt = crate::level_facts_tests::attempt_after(id, 0, &[]);
        attempt.host = "0".into();
        attempt.phase = Phase::Ended;
        attempt.cleaned = true;
        let reply = RunnerReply {
            host: Some("0".into()),
            attempt: Some(attempt),
            ..Default::default()
        };
        settle_task(&mut c, id, Ok(reply), 632_003).unwrap();
    }
    c.host_answered("0", 632_004);
    let placed = c.state.pool.as_mut().unwrap().admit_next(|_| true).unwrap();
    assert_eq!(placed.admission.id, JobId::new("waiting"));
}

#[test]
fn last_lost_load_hold_restores_availability_on_the_recovery_reply() {
    use crate::{pool_service::settle_task, runner_transport::RunnerReply};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = remote_pool(dir.path());
    c.host_answered("0", 0);
    set_load(owner_ledger(&mut c), 95.0, 6000);
    assert!(refresh(&mut c, 6000));
    c.contact_tick(31_000).unwrap();
    c.contact_tick(631_000).unwrap();
    assert!(owner_ledger(&mut c).is_frozen(&JobId::new("newest")));

    for key in ["job-1", "older", "~newest"] {
        let id = key.trim_start_matches('~');
        let mut attempt = crate::level_facts_tests::attempt_after(id, 0, &[]);
        attempt.host = "0".into();
        attempt.phase = Phase::Ended;
        attempt.cleaned = true;
        let reply = RunnerReply {
            host: Some("0".into()),
            instance: Some("owner".into()),
            attempt: Some(attempt),
            ..Default::default()
        };
        settle_task(&mut c, key, Ok(reply), 632_000).unwrap();
        assert!(c.ended_host_lost(id));
        assert_eq!(
            c.state.pool.as_ref().unwrap().hosts["0"].available,
            id == "newest"
        );
    }
}

#[test]
fn pool_load_age_does_not_rewind_brake_accounting() {
    use crate::{pool_service::settle_task, runner_transport::RunnerReply};
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = remote_pool(dir.path());
    set_load(owner_ledger(&mut c), 95.0, 9_900);
    let before = owner_ledger(&mut c).brake_totals().0;
    let reply = RunnerReply {
        host: Some("0".into()),
        cpu_loads: (0..8).map(|id| (id, [95.0; 2])).collect(),
        cpu_load_age: Some(Duration::from_millis(900)),
        cpu_load_requested: Some(Instant::now()),
        ..Default::default()
    };
    settle_task(&mut c, "%load:0", Ok(reply), 10_000).unwrap();
    let ledger = owner_ledger(&mut c);
    ledger.update_load_brake(10_000);
    assert_eq!(ledger.brake_totals().0 - before, 100);
    assert!(ledger.cpu_loads.as_ref().unwrap().0 <= 9_100);
}

fn remote_pool(path: &std::path::Path) -> crate::Coordinator<crate::store::SqliteStore> {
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

fn owner_ledger(c: &mut crate::Coordinator<crate::store::SqliteStore>) -> &mut wrq_core::Ledger {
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

fn running_pool(path: &std::path::Path) -> crate::Coordinator<crate::store::SqliteStore> {
    let mut c = make_pool(path, 8, &[("job-1", 1), ("older", 8), ("newest", 1)]);
    for id in ["older", "newest"] {
        c.state.jobs.get_mut(id).unwrap().job_file += "\nfreeze=true\n";
    }
    c
}

fn pve_toml() -> &'static str {
    include_str!("../../../../../examples/mgr-host/host.toml")
}

pub(crate) fn forgejo_config() -> wrq_core::ForgejoConfig {
    HostConfig::parse(pve_toml())
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone()
}

fn make_pool(
    path: &std::path::Path,
    size: u32,
    jobs: &[(&str, u32)],
) -> crate::Coordinator<crate::store::SqliteStore> {
    let mut c = fixtures::basic(path).unwrap();
    let ids: Vec<_> = (0..size).collect();
    let config = HostConfig::parse(&format!("[cpus]\ntla=[]\ngeneral={ids:?}\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true\nsettle_secs=0\nramp_max_secs=1\nwarmup_secs=0\n")).unwrap();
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
fn check_thresholds(mut c: crate::Coordinator<crate::store::SqliteStore>, config: HostConfig) {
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
    c.handle(&renew, deadline - 1).unwrap();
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

    let config = HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[16,17,18,19,20,21,22,23,24,25,26,27]\ngeneral=[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true\nwarmup_secs=0\n").unwrap();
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
