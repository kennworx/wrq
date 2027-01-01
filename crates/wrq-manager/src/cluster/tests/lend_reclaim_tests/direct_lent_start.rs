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
    let model = crate::manager_tests::tla_submission();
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
            crate::update_apply::tests::write_intent(dir.path(), "1.2.3", "2.3.4", 4, &[]);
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
        let observe = |coordinator: &mut Manager<SqliteStore>| {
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
            wrq_runner::ExecRequest {
                quint: None,
                prior_levels: Vec::new(),
                prior_running_ms: 0,
                recovery: None,
                engine: wrq_core::Engine::Tlx,
                autosymmetry: true,
                spec: "model".into(),
                options: Vec::new(),
                cpus: 2,
                memory_mib: 64,
                cap_secs: 3600,
                disk_cap_bytes: None,
                identity: "test".into(),
                simulate: None,
                continue_on_error: false,
                coverage: None,
                env: std::collections::BTreeMap::new(),
            }
            .publish(&model_runner.directory(&id).join("exec.sqlite"))
            .unwrap();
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
