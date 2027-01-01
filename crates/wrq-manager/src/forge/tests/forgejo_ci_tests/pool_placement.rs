/// A pool of hosts on the given platforms; those named in `ci` carry a `forgejo` table with the
/// given runner image.
fn pool_with_ci(platforms: &[&str], ci: &[(&str, &str)]) -> wrq_core::Pool {
    let mut pool = crate::pool_config_tests::pool(platforms);
    for (name, host) in &mut pool.hosts {
        let forgejo = ci.iter().find(|(host, _)| host == name).map_or_else(String::new, |(_, image)| {
            format!("[forges.forgejo]\nkind = 'forgejo'\napi_url=\"u\"\nrepositories=[\"owner/repo\"]\ntoken_file=\"/t\"\nimage={image:?}\n")
        });
        let text = format!(
            "[cpus]\ntla=[0]\ngeneral=[1,2,3,4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n{forgejo}"
        );
        host.ledger.reload(HostConfig::parse(&text).unwrap());
    }
    pool
}

fn open_pool(dir: &Path, pool: wrq_core::Pool) -> Manager<SqliteStore> {
    Manager::open_pool(
        SqliteStore::open(&dir.join("state.sqlite")).unwrap(),
        dir.into(),
        pool,
        120_000,
    )
    .unwrap()
}

#[test]
fn pool_intake_reserves_only_the_forgejo_pin_and_records_only_success() {
    use crate::runner_transport::{RunnerClient, RunnerReply, RunnerRequest};
    struct PinRunner;
    impl RunnerClient for PinRunner {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            anyhow::ensure!(
                request.expected_host.as_deref() == Some("1"),
                "wrong Forgejo pin"
            );
            Ok(RunnerReply {
                host: Some("1".into()),
                ..RunnerReply::default()
            })
        }
    }
    let dir = root();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", dir.path());
    let mut coordinator = open_pool(
        dir.path(),
        pool_with_ci(&["linux/amd64", "linux/amd64"], &[("1", "runner:b")]),
    );
    let jobs = waiting(&["h"]);
    coordinator
        .runners
        .insert("1".into(), std::sync::Arc::new(PinRunner));
    assert!(coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    assert!(coordinator.state.ci_handles.is_empty());
    let remotes = coordinator.runners.clone();
    let started = std::time::Instant::now();
    while coordinator.state.ci_handles.is_empty() {
        assert!(started.elapsed() < Duration::from_secs(2));
        coordinator.advance_pool_intake(&remotes, 2).unwrap();
        std::thread::yield_now();
    }
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("h")].host.as_deref(),
        Some("1")
    );
}

// r[verify ci.intake-rollback]
#[test]
fn pool_intake_forgejo_handle_withdrawn_before_reserve_completes() {
    forgejo_intake_refused(true);
}

// r[verify ci.intake-rollback]
#[test]
fn pool_intake_forgejo_save_failure_rolls_back_handle() {
    forgejo_intake_refused(false);
}

fn forgejo_intake_refused(withdrawn: bool) {
    struct Runner;
    impl crate::runner_transport::RunnerClient for Runner {
        fn call(
            &self,
            request: &crate::runner_transport::RunnerRequest,
        ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
            Ok(crate::runner_transport::RunnerReply {
                host: request.expected_host.clone(),
                ..Default::default()
            })
        }
    }
    let dir = root();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", dir.path());
    let mut coordinator = open_pool(
        dir.path(),
        pool_with_ci(&["linux/amd64"], &[("0", "runner:a")]),
    );
    coordinator.runners.insert("0".into(), Arc::new(Runner));
    let remotes = coordinator.runners.clone();
    coordinator
        .place_ci_jobs(&waiting(&["h"]), 0, FORGET_AFTER_MS)
        .unwrap();
    if withdrawn {
        coordinator.place_ci_jobs(&[], 1, FORGET_AFTER_MS).unwrap();
    } else {
        rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap()
            .execute_batch("CREATE TRIGGER fail_save BEFORE INSERT ON ledger_state BEGIN SELECT RAISE(ABORT, 'failed enqueue'); END;").unwrap();
    }
    let mut tasks = crate::pool_service::Tasks::new();
    let start = Instant::now();
    while coordinator.deferred_intake.is_some() {
        assert!(start.elapsed() < Duration::from_secs(2));
        crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 2).unwrap();
        std::thread::yield_now();
    }
    assert!(coordinator.state.ci_handles.is_empty());
    assert!(coordinator.state.jobs.is_empty());
}

const GITHUB_ONLY: &str = "[forges.cloud]\nkind='github'\nrepositories=['owner/repo']\ntoken_file='/unused'\njob_label='wrq-ci'\nimage='example.invalid/actions-runner:current'\n";

#[test]
fn github_forge_does_not_change_the_single_forgejo_namespace() {
    use crate::forge_adapter::{ForgeAdapter, Forgejo};

    let dir = root();
    let mut config = host("http://forgejo.invalid", "/unused", "/cfg");
    config.forgejo_mut("forgejo").unwrap().freeze_cap_secs = 30.try_into().unwrap();
    config.forges.extend(
        HostConfig::parse(&format!("{HOST}{GITHUB_ONLY}"))
            .unwrap()
            .forges,
    );
    let mut coordinator = open(dir.path(), config);
    assert_eq!(Forgejo::default_name(&coordinator.state), Some("forgejo"));
    assert_eq!(coordinator.state.legacy_ci.name(), Some("forgejo"));
    assert!(Forgejo::settings_for(&coordinator.state, Some("cloud")).is_none());
    let config = coordinator.state.ledger.config();
    assert_eq!(config.ci_freeze_cap_secs(), 30);
    assert_eq!(config.ci_freeze_cap_secs_for(Some("forgejo")), 30);
    assert_eq!(config.ci_freeze_cap_secs_for(Some("cloud")), 120);
    coordinator
        .place_ci_jobs(&waiting(&["same"]), 1, FORGET_AFTER_MS)
        .unwrap();
    let job = &coordinator.state.jobs[&ci_job_id("same")];
    assert_eq!(
        Forgejo::job_config(&coordinator.state, job)
            .unwrap()
            .freeze_cap_secs
            .get(),
        30
    );
}

#[test]
fn github_forge_only_host_does_not_mask_later_forgejo_host() {
    let dir = root();
    let mut pool = pool_with_ci(&["linux/amd64", "linux/arm64"], &[("1", "runner:b")]);
    let mut first = pool.hosts["0"].ledger.config().clone();
    first.forges = HostConfig::parse(&format!("{HOST}{GITHUB_ONLY}"))
        .unwrap()
        .forges;
    pool.hosts.get_mut("0").unwrap().ledger.reload(first);
    let mut coordinator = open_pool(dir.path(), pool);
    coordinator
        .place_ci_jobs(&waiting(&["same"]), 1, FORGET_AFTER_MS)
        .unwrap();
    let job = &coordinator.state.jobs[&ci_job_id("same")];
    assert_eq!(job.host.as_deref(), Some("1"));
    assert_eq!(job.ci.as_ref().unwrap().image, "runner:b");
}

#[test]
fn a_ci_job_is_queued_in_a_pool_pinned_to_the_platform_of_the_host_that_has_the_ci_settings() {
    let dir = root();
    let mut coordinator = open_pool(
        dir.path(),
        pool_with_ci(&["linux/amd64"], &[("0", "runner:a")]),
    );
    assert!(coordinator
        .place_ci_jobs(&waiting(&["h"]), 0, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    assert_eq!(
        coordinator.state.pool.as_ref().unwrap().waiting_ids(),
        [JobId::new(ci_job_id("h"))]
    );
    // Hosts of several platforms need a platform for every container job; the CI job names its
    // host's, so it is placed, and a host without the settings is not asked to run it.
    let mixed = root();
    let mut coordinator = open_pool(
        mixed.path(),
        pool_with_ci(&["linux/amd64", "linux/arm64"], &[("1", "runner:b")]),
    );
    assert!(coordinator
        .place_ci_jobs(&waiting(&["h"]), 0, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    let job = &coordinator.state.jobs[&ci_job_id("h")];
    assert_eq!(job.host.as_deref(), Some("1"));
    assert_eq!(
        job.platforms.as_deref(),
        Some(&["linux/arm64".to_owned()][..])
    );
    assert_eq!(job.ci.as_ref().unwrap().image, "runner:b");
}

// r[verify ci.settings-pin]
#[test]
fn a_ci_job_never_runs_on_another_host_than_the_one_whose_settings_it_froze() {
    let dir = root();
    // Two hosts of one platform with different CI settings; only the first with a table is used.
    let mut coordinator = open_pool(
        dir.path(),
        pool_with_ci(
            &["linux/amd64", "linux/amd64"],
            &[("0", "runner:a"), ("1", "runner:b")],
        ),
    );
    let pool = |coordinator: &mut Manager<SqliteStore>| coordinator.state.pool.take().unwrap();
    let mut held = pool(&mut coordinator);
    let holder = wrq_core::JobRequest {
        id: JobId::new("holder"),
        kind: wrq_core::JobKind::Container,
        priority: None,
        cpus: Some(4),
        memory_mib: Some(128),
        size: None,
    };
    held.submit(wrq_core::PoolJob {
        source: None,
        name: None,
        request: holder,
        platforms: None,
        volumes: std::collections::BTreeSet::new(),
        pinned: Some("0".into()),
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    })
    .unwrap();
    assert_eq!(held.admit_next(|_| true).unwrap().host, "0");
    coordinator.state.pool = Some(held);

    coordinator
        .place_ci_jobs(&waiting(&["h"]), 0, FORGET_AFTER_MS)
        .unwrap();
    let job = &coordinator.state.jobs[&ci_job_id("h")];
    assert_eq!(job.ci.as_ref().unwrap().image, "runner:a");
    assert_eq!(job.host.as_deref(), Some("0"));
    // Host 1 is idle and has room, yet the job waits for host 0.
    let pool = coordinator.state.pool.as_mut().unwrap();
    assert!(pool.admit_next(|_| true).is_none());
    assert!(pool.finish(&JobId::new("holder")));
    let admitted = pool.admit_next(|_| true).unwrap();
    assert_eq!(
        (admitted.host.as_str(), admitted.admission.id),
        ("0", JobId::new(ci_job_id("h")))
    );
}

// r[verify ci.registration-snapshot]
// r[verify ci.pool-placement]
#[test]
fn pooled_forgejo_registration_survives_restart_without_inline_ledger_data() {
    use crate::runner_transport::{RunnerClient, RunnerReply, RunnerRequest};

    struct StartRunner(Vec<u8>);
    impl RunnerClient for StartRunner {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            assert_eq!(request.verb, "runner-start");
            let job = request.job.as_ref().unwrap();
            assert_eq!(job.host.as_deref(), Some("1"));
            let wire = serde_json::to_value(request)?;
            let ci = &wire["job"]["ci"];
            let bytes: Vec<u8> = serde_json::from_value(ci["registration_bytes"].clone())?;
            assert!(serde_json::from_slice::<serde_json::Value>(&bytes)?
                == serde_json::from_slice::<serde_json::Value>(&self.0)?);
            assert!(ci.get("registration_snapshot").is_none());
            let ledger = crate::db_records::to_value(job)?;
            assert!(ledger["ci"].get("registration_bytes").is_none());
            Ok(RunnerReply {
                host: Some("1".into()),
                ..RunnerReply::default()
            })
        }
    }

    let dir = root();
    let source = dir.path().join("registration");
    let frozen = format!("  {}\n", runner_json());
    private_file(&source, 0o600, &frozen);

    let mut pool = pool_with_ci(&["linux/amd64", "linux/amd64"], &[("0", "runner:a")]);
    let settings = &mut pool.hosts.get_mut("0").unwrap().ledger;
    let mut config = settings.config().clone();
    let forge = config.forgejo_mut("forgejo").unwrap();
    forge.registration_file = source.display().to_string();
    forge.config_dir = dir.path().join("config").display().to_string();
    settings.reload(config);

    let id = ci_job_id("frozen");
    let mut coordinator = open_pool(dir.path(), pool.clone());
    assert!(coordinator
        .place_ci_jobs(&waiting(&["frozen"]), 1, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    drop(coordinator);
    std::fs::remove_file(source).unwrap();

    let mut coordinator = open_pool(dir.path(), pool);
    let job = &coordinator.state.jobs[&id];
    assert!(job.host.is_none());
    let ci = job.ci.as_ref().unwrap();
    assert!(ci.registration_bytes.is_none());
    let snapshot = ci.registration_snapshot_path(dir.path()).unwrap().unwrap();
    assert_eq!(mode(snapshot.parent().unwrap()), 0o700);
    assert_eq!(mode(&snapshot), 0o600);
    let mut local = ci.clone();
    crate::forgejo_ci::resolve_registration(&mut local, &job.tree).unwrap();
    assert_ne!(local.registration_file, snapshot);
    assert_eq!(mode(&local.registration_file), 0o600);
    assert!(Registration::read(&local.registration_file).unwrap() == Registration::parse(&frozen).unwrap());
    let db = wrq_runner::snapshot_db::open(&snapshot).unwrap();
    let saved = db.query_row(
        "SELECT runner_id,runner_name FROM forgejo_registration",
        [], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
    ).unwrap();
    assert_eq!(saved, (7, "wrq-host1".into()));

    let hosts = &mut coordinator.state.pool.as_mut().unwrap().hosts;
    hosts.get_mut("0").unwrap().accept = Some(wrq_core::PoolAccept {
        kinds: Some(vec![]),
        ..Default::default()
    });
    coordinator
        .runners
        .insert("1".into(), Arc::new(StartRunner(frozen.into_bytes())));
    let remotes = coordinator.runners.clone();
    let mut tasks = crate::pool_service::Tasks::new();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 2).unwrap();
    tasks.remove(&id).unwrap().join().unwrap().unwrap();
}

#[test]
fn pooled_ci_rejects_profiles_that_need_forbidden_lent_cpus() {
    for opt_in in [false, true] {
        let dir = root();
        let mut config = pool_with_ci(&["linux/amd64"], &[("0", "runner:a")]);
        let host = config.hosts.get_mut("0").unwrap();
        let mut lending = HostConfig::parse(
            "lend_tla_as_pool=true\n[cpus]\ngeneral=[0,1]\ntla=[4,5,6,7]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n",
        ).unwrap();
        lending.lend_ci_as_pool = opt_in;
        lending.forges.clone_from(&host.ledger.config().forges);
        host.ledger.reload(lending);
        let mut coordinator = open_pool(dir.path(), config);
        let result = coordinator.place_ci_jobs(&waiting(&["lent"]), 1, FORGET_AFTER_MS);
        let pool = coordinator.state.pool.as_mut().unwrap();
        if opt_in {
            assert!(result.unwrap().is_none());
            assert_ci_lending(pool.clone(), &JobId::new(ci_job_id("lent")), true);
        } else {
            assert!(result.unwrap().unwrap().to_string().contains("no host"));
            assert!(pool.waiting_ids().is_empty());
            assert!(coordinator.state.jobs.is_empty());
        }
    }
}

// r[verify ci.pool-lending]
#[test]
fn pooled_ci_lending_requires_host_opt_in_after_restart() {
    for opt_in in [false, true] {
        let dir = root();
        let mut config = pool_with_ci(&["linux/amd64"], &[("0", "runner:a")]);
        let host = config.hosts.get_mut("0").unwrap();
        let mut lending = HostConfig::parse(
            "lend_tla_as_pool=true\n[cpus]\ngeneral=[0,1,2,3]\ntla=[4,5,6,7]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n",
        ).unwrap();
        lending.lend_ci_as_pool = opt_in;
        lending.forges.clone_from(&host.ledger.config().forges);
        host.ledger.reload(lending);
        let mut coordinator = open_pool(dir.path(), config.clone());
        let mut filler_submission = crate::fixtures::container_submission("filler").unwrap();
        filler_submission.job_file = filler_submission.job_file.replace("cpus = 1", "cpus = 4");
        crate::fixtures::submit(&mut coordinator, filler_submission, 0).unwrap();
        let pool = coordinator.state.pool.as_mut().unwrap();
        assert!(pool.withdraw(&JobId::new("filler")));
        pool.submit(wrq_core::PoolJob {
            source: None,
            name: None,
            request: wrq_core::JobRequest {
                id: JobId::new("filler"),
                kind: wrq_core::JobKind::Container,
                priority: None,
                cpus: Some(4),
                memory_mib: Some(128),
                size: None,
            },
            platforms: None,
            volumes: Default::default(),
            pinned: Some("0".into()),
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            requires_privileged: false,
            ci: false,
        })
        .unwrap();
        assert!(
            !pool
                .admit_next(|_| true)
                .unwrap()
                .admission
                .tests_pool
                .unwrap()
                .lent
        );
        let filler_job = coordinator.state.jobs.get_mut("filler").unwrap();
        filler_job.phase = wrq_runner::Phase::Running;
        filler_job.host = Some("0".into());
        coordinator
            .place_ci_jobs(&waiting(&["lent"]), 1, FORGET_AFTER_MS)
            .unwrap();
        let id = JobId::new(ci_job_id("lent"));
        let pool = coordinator.state.pool.as_mut().unwrap();
        assert_ci_lending(pool.clone(), &id, opt_in);

        // Simulate an older coordinator saving the queue without the marker. Exercise
        // both a waiting record and one retained for retry of a refused start.
        if opt_in {
            assert_eq!(pool.admit_selected(|_, _| true).unwrap().admission.id, id);
            let ci_job = coordinator.state.jobs.get_mut(&id.to_string()).unwrap();
            ci_job.phase = wrq_runner::Phase::Running;
            ci_job.host = Some("0".into());
        }
        let pool = coordinator.state.pool.as_mut().unwrap();
        let mut saved = serde_json::to_value(pool).unwrap();
        let queued = if opt_in {
            &mut saved["pending_starts"][id.to_string()][0]
        } else {
            &mut saved["waiting"][0]
        };
        assert_eq!(
            queued.as_object_mut().unwrap().remove("ci"),
            Some(true.into())
        );
        coordinator.state.pool = Some(serde_json::from_value(saved).unwrap());
        coordinator
            .store
            .save_as(&coordinator.state, "legacy_ci_pool")
            .unwrap();
        drop(coordinator);

        let mut restarted = open_pool(dir.path(), config);
        let mut pool = restarted.state.pool.take().unwrap();
        if opt_in {
            assert!(pool.retry_refused_start(&id));
            assert_eq!(
                serde_json::to_value(&pool).unwrap()["waiting"][0]["ci"],
                true
            );
        }
        assert_ci_lending(pool, &id, opt_in);
    }
}

fn assert_ci_lending(mut pool: wrq_core::Pool, id: &JobId, opt_in: bool) {
    let placed = pool.admit_next(|_| true);
    if opt_in {
        let adm = placed.unwrap().admission;
        assert_eq!(&adm.id, id);
        let share = adm.tests_pool.unwrap();
        assert!(share.lent);
        assert_eq!(share.ids, [4, 5, 6, 7]);
    } else {
        assert!(
            placed.is_none(),
            "CI job borrowed without opt-in: {placed:?}"
        );
        assert_eq!(pool.waiting_ids(), std::slice::from_ref(id));
        assert!(pool.finish(&JobId::new("filler")));
        let admitted = pool.admit_next(|_| true).unwrap().admission;
        assert_eq!(&admitted.id, id);
        let share = admitted.tests_pool.unwrap();
        assert!(!share.lent);
        assert_eq!(share.ids, [0, 1, 2, 3]);
    }
}
