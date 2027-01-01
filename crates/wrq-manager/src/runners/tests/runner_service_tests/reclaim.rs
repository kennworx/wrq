#[test]
fn recovery_absence_names_the_replacement_instance_not_the_containers_owner() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let original =
        wrq_runner::Runner::open(dir.path().join("original"), Default::default()).unwrap();
    let replacement =
        wrq_runner::Runner::open(dir.path().join("replacement"), Default::default()).unwrap();
    assert_ne!(original.instance(), replacement.instance());
    let labels = format!(
        "create --name surviving --label wrq.managed=true --label wrq.component=job --label wrq.runner={} --label wrq.host=local --label wrq.job=missing alpine:3.20 sleep 300",
        original.instance()
    );
    assert_eq!(
        fake.docker(&labels.split_whitespace().collect::<Vec<_>>())
            .code,
        0
    );
    let request = RunnerRequest::new("runner-recover", "missing");
    let reply = respond_to(dir.path(), &replacement, &request);
    assert_eq!(reply.host.as_deref(), Some("local"));
    assert!(reply.safe_to_release);
    assert_eq!(reply.instance.as_deref(), Some(replacement.instance()));
    assert_eq!(original.resources("missing").unwrap().len(), 1);
    assert!(!respond_to(dir.path(), &original, &request).safe_to_release);
    assert_eq!(fake.docker(&["rm", "--force", "surviving"]).code, 0);
}

#[test]
fn pool_lent_cleanup_proof_survives_a_lost_reply_and_runner_restart() {
    let fake = wrq_runner::MockEngine::install();
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let root = temp.path().canonicalize().unwrap();
    let attempts = root.join("attempts");
    let open =
        || wrq_runner::Runner::open(attempts.clone(), wrq_runner::RunnerConfig::default()).unwrap();
    let runner = open();
    let mut request = RunnerRequest::new("runner-recover", "missing-lent");
    request.expected_host = Some(runner.config().host.clone());
    request.check_lent_create = true;
    assert!(!respond_to(&root, &runner, &request).lent_create_settled);
    fs::write(attempts.join("lent-create-missing-lent"), "prior-boot").unwrap();
    let labels = format!(
        "create --name lent-survivor --label wrq.managed=true --label wrq.component=job --label wrq.runner={} --label wrq.host=local --label wrq.job=missing-lent alpine:3.20 sleep 300",
        runner.instance()
    );
    assert_eq!(
        fake.docker(&labels.split_whitespace().collect::<Vec<_>>())
            .code,
        0
    );

    let mut close = RunnerRequest::new("runner-close-start", &request.id);
    close.expected_host.clone_from(&request.expected_host);
    close.start_confirmation_instance = Some(runner.instance().into());
    let uncertain = respond_to(&root, &runner, &close);
    assert!(uncertain.error.unwrap().contains("cleanup not confirmed"));
    assert!(uncertain.closed_start.is_none() && !uncertain.safe_to_release);

    let lost = respond_to(&root, &runner, &request);
    assert!(lost.lent_create_settled && lost.attempt.is_none());
    assert_eq!(fake.docker(&["inspect", "lent-survivor"]).code, 1);
    drop(runner);
    let runner = open();
    let retried = respond_to(&root, &runner, &request);
    assert!(
        retried.lent_create_settled && retried.attempt.is_none(),
        "retry after lost reply: {:?}",
        retried.error
    );
    assert_close_state(&root, &runner, &close, "finished_and_cleaned_up");
}

#[test]
fn pool_cpuset_moves_are_ordered_after_restart_and_scoped_to_one_attempt() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (job, _) = submitted(&root);
    let pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let open = |host: &str| {
        wrq_runner::Runner::open(
            root.join(host).join("attempts"),
            wrq_runner::RunnerConfig {
                host: host.into(),
                tla_cpus: vec![8],
                ..Default::default()
            },
        )
        .unwrap()
    };
    let start = |runner: &wrq_runner::Runner, lent: bool| {
        let mut request = RunnerRequest::new("runner-start", &job.id);
        request.job = Some(job.clone());
        request.archive = Some(sleeping_archive());
        request.admission = Some(wrq_core::Admission {
            cpu_rounded_from: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
            id: wrq_core::JobId::new(&job.id),
            cpus: vec![0],
            borrowed: vec![],
            memory_mib: 128,
            tests_pool: lent.then_some(wrq_core::TestsShare {
                ids: vec![8],
                cpus: 1,
                lent,
            }),
        });
        let runner_root = root.join(&runner.config().host);
        if lent {
            let mut wrong = request.clone();
            wrong.expected_host = Some(runner.config().host.clone());
            wrong
                .admission
                .as_mut()
                .unwrap()
                .tests_pool
                .as_mut()
                .unwrap()
                .ids = vec![9];
            assert!(respond_to(&runner_root, runner, &wrong)
                .error
                .unwrap()
                .contains("TLA CPUs"));
            request.expected_host = Some(runner.config().host.clone());
        }
        let reply = respond_to(&runner_root, runner, &request);
        assert!(reply.error.is_none(), "{:?}", reply.error);
        assert_eq!(reply.lent_create_settled, lent);
        assert_eq!(reply.attempt.unwrap().phase, wrq_runner::Phase::Running);
        runner.resources(&job.id).unwrap().pop().unwrap()
    };
    let mut hosts = pool.hosts.keys();
    let host = hosts.next().unwrap();
    let first = open(host);
    let second = open(hosts.next().unwrap());
    let first_id = start(&first, true);
    let second_id = start(&second, false);
    let sidecar = "move-sidecar";
    let create = format!(
        "create --name {sidecar} --label wrq.managed=true --label wrq.component=job --label wrq.runner={} --label wrq.host={host} --label wrq.job={} alpine:3.20 sleep 300",
        first.instance(),
        job.id
    );
    assert_eq!(
        fake.docker(&create.split_whitespace().collect::<Vec<_>>())
            .code,
        0
    );
    let mut request =
        serde_json::to_value(RunnerRequest::new("runner-move-cpuset", &job.id)).unwrap();
    request["expected_host"] = serde_json::json!(host);
    request["placement_move"] =
        serde_json::json!({"instance":first.instance(), "generation":2, "cpus":[8,9], "lent":true});
    let call = |runner: &wrq_runner::Runner, request: &serde_json::Value| {
        respond_json(
            &root.join(&runner.config().host),
            runner,
            &AttemptLocks::default(),
            request,
        )
    };
    assert!(call(&second, &request)
        .error
        .unwrap()
        .contains("host mismatch"));
    let mut wrong = request.clone();
    wrong["placement_move"]["instance"] = serde_json::json!(second.instance());
    assert!(call(&first, &wrong).error.unwrap().contains("instance"));
    let mut invalid = request.clone();
    invalid["placement_move"]["cpus"] = serde_json::json!([]);
    assert!(call(&first, &invalid)
        .error
        .unwrap()
        .contains("positive generation and CPUs"));
    let record = first.directory(&job.id).join("placement.sqlite");
    fs::create_dir(&record).unwrap();
    assert!(call(&first, &request).error.is_some());
    fs::remove_dir(&record).unwrap();
    let reply = call(&first, &request);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    drop(first);
    let first = open(host);
    let lent = || -> bool {
        wrq_runner::snapshot_db::load(&record, |db| {
            db.query_row("SELECT lent FROM placement", [], |row| row.get(0))
        })
        .unwrap()
    };
    assert!(lent());
    let calls = fake.calls();
    assert!(call(&first, &request).error.is_none());
    let mut late = request.clone();
    late["placement_move"]["cpus"] = serde_json::json!([8]);
    assert!(call(&first, &late).error.unwrap().contains("conflict"));
    late["placement_move"]["generation"] = serde_json::json!(1);
    assert!(call(&first, &late).error.unwrap().contains("stale"));
    assert_eq!(
        fake.calls(),
        calls,
        "duplicate or stale move reached Docker"
    );
    for (id, expected) in [(&*first_id, "8,9"), (sidecar, "8,9"), (&*second_id, "0")] {
        let value: serde_json::Value =
            serde_json::from_str(&fake.docker(&["inspect", id]).text()).unwrap();
        assert_eq!(value[0]["HostConfig"]["CpusetCpus"], expected);
    }
    // The engine loses a sidecar after inspection but before its update.
    let side_id: serde_json::Value =
        serde_json::from_str(&fake.docker(&["inspect", sidecar]).text()).unwrap();
    let side_id = side_id[0]["Id"].as_str().unwrap().to_string();
    fake.on_call(move |engine, op| {
        if op.starts_with("update_cpuset ") && op.ends_with(" 7") {
            return Some(Err(std::io::Error::other("update failed")));
        }
        if op.starts_with(&format!("update_cpuset {side_id} ")) {
            engine.docker(&["rm", "--force", &side_id]);
        }
        None
    });
    let mut reclaim = request.clone();
    reclaim["placement_move"] =
        serde_json::json!({"instance":first.instance(), "generation":3, "cpus":[0]});
    let reply = call(&first, &reclaim);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    assert!(!lent());
    assert_eq!(fake.docker(&["inspect", sidecar]).code, 1);
    let main: serde_json::Value =
        serde_json::from_str(&fake.docker(&["inspect", &first_id]).text()).unwrap();
    assert_eq!(main[0]["HostConfig"]["CpusetCpus"], "0");
    assert_eq!(main[0]["State"]["Running"], true);
    // A failed update on a surviving container still fences later requests.
    let mut next = reclaim;
    next["placement_move"]["generation"] = serde_json::json!(4);
    next["placement_move"]["cpus"] = serde_json::json!([7]);
    assert!(call(&first, &next).error.unwrap().contains("docker update"));
    next["placement_move"]["generation"] = serde_json::json!(5);
    drop(first);
    let first = open(host);
    let calls = fake.calls();
    let reply = call(&first, &next);
    assert!(!reply.safe_to_release);
    assert!(reply.error.unwrap().contains("update outcome is unknown"));
    assert_eq!(fake.calls(), calls);

    for runner in [&first, &second] {
        let reply = respond_to(
            &root.join(&runner.config().host),
            runner,
            &RunnerRequest::new("runner-cancel", &job.id),
        );
        assert!(reply.error.is_none(), "{:?}", reply.error);
    }
}
