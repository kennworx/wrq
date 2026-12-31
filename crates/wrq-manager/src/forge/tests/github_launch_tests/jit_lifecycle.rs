// r[verify ci.github-jit]
// r[verify ci.github-result]
// r[verify ci.github-cleanup]
// r[verify ci.routing-label]
// r[verify ci.private-launch]
#[test]
fn github_start_launches_jit_runner_and_reads_conclusion_with_retry_and_cleanup() {
    let _fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = write_token(dir.path());
    let engine_sock = dir.path().join("engine.sock");
    let engine_listener = UnixListener::bind(&engine_sock).unwrap();
    let _engine_accept = thread::spawn(move || {
        while let Ok((mut stream, _)) = engine_listener.accept() {
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(50)));
            let mut buf = [0_u8; 512];
            if stream.read(&mut buf).unwrap_or(0) > 0 {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        }
    });
    std::env::set_var("WRQ_CONTAINER_SOCKET", &engine_sock);

    let api_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api_url = format!("http://{}", api_listener.local_addr().unwrap());

    let toml = github_host_toml(&api_url, &token);
    let host = HostConfig::parse(&toml).unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coordinator = Manager::open(store, dir.path().to_path_buf(), host, 30_000).unwrap();

    // Verify ForgeAdapter settings_for + provision preserves ForgeSource metadata.
    let (settings, pin) = Github::settings_for(&coordinator.state, Some("github")).unwrap();
    assert!(pin.is_none());
    let waiting = WaitingJob {
        handle: "555".into(),
        labels: vec!["wrq-ci".into(), "cpu-4".into(), "mem-8".into()],
        repo_id: 1,
        run_id: 99,
        name: "gate".into(),
        head_sha: Some("a".repeat(40)),
        metadata: Some(ForgeSource {
            forge: "github".into(),
            forge_name: None,
            repo_id: 1,
            run_id: 99,
            project: "martynovs/wrq".into(),
            commit: Some("a".repeat(40)),
            run: Some(7),
            r#ref: Some("main".into()),
            branch: Some("main".into()),
            branch_checked: true,
            run_url: Some("https://github.com/martynovs/wrq/actions/runs/99".into()),
            title: Some("Main gate".into()),
            workflow_id: None,
            actor: Some("martynovs".into()),
            event: Some("push".into()),
            resolved_repository: true,
        }),
    };
    let provisioned = Github::provision(&settings, "martynovs/wrq", &waiting)
        .unwrap()
        .unwrap();
    assert_eq!(provisioned.metadata.actor.as_deref(), Some("martynovs"));
    assert_eq!(provisioned.metadata.branch.as_deref(), Some("main"));
    let mut skipped = waiting.clone();
    skipped.labels = vec!["ubuntu-latest".into()];
    assert!(Github::provision(&settings, "martynovs/wrq", &skipped)
        .unwrap()
        .is_none());
    // Fallback metadata + default name when WaitingJob has no pre-captured metadata or name.
    let mut bare = waiting.clone();
    bare.metadata = None;
    bare.name.clear();
    let bare_prov = Github::provision(&settings, "martynovs/wrq", &bare)
        .unwrap()
        .unwrap();
    assert_eq!(bare_prov.name, "ci");
    assert_eq!(bare_prov.metadata.forge, "github");

    coordinator
        .apply_named_ci_poll::<Github>(
            Some("github"),
            &[("martynovs/wrq".to_owned(), waiting)],
            false,
            wrq_core::UnixMillis::from_millis(1_000),
            crate::forge_adapter::FORGET_AFTER,
        )
        .unwrap();
    let job_id = coordinator.state.jobs.keys().next().unwrap().clone();
    let job = coordinator.state.jobs.get(&job_id).unwrap().clone();
    assert!(job.is_ci());
    assert_eq!(job.ci_kind_label(), "GitHub CI job");
    assert!(job.public().github_ci.is_none());
    assert!(job.figures_key().is_some());
    assert_eq!(job.waiting_figures_key(), job.figures_key());
    let expected_runner = format!("wrq-{}", job.id);
    assert!(!job.github_ci.as_ref().unwrap().requires_settings_host());

    // Exercise GitHub-specific wording in http_views (load_freeze_note) and pool_contact (loss_message).
    let mut frozen_job = job.clone();
    let mut frozen_status = crate::AttemptStatus::from(&crate::pool_service_tests::ended_attempt());
    frozen_status.overload_freeze = Some(wrq_runner::FreezeTime::default());
    frozen_job.attempt = Some(frozen_status);
    let view = crate::http_views::job(&coordinator.state, &frozen_job, "local", true).unwrap();
    let note = view["note"].as_str().unwrap_or_default();
    assert!(note.contains("GitHub's timeout keeps running"), "{note}");
    let lost = crate::pool_contact::loss_message(
        &job,
        "box-a",
        wrq_core::JobAction::EndExpiredPlacement,
        None,
        1,
    );
    assert!(
        lost.contains("GitHub Actions job may still be running"),
        "{lost}"
    );

    let server = serve_http_sequence(
        api_listener,
        vec![
            // 1. generate-jitconfig succeeds
            (
                "201 Created",
                format!(
                    r#"{{"runner":{{"id":88,"name":"{expected_runner}"}},"encoded_jit_config":"aml0"}}"#
                ),
            ),
            // 2. First get_job returns in_progress (triggers retry)
            (
                "200 OK",
                format!(
                    r#"{{"id":555,"status":"in_progress","conclusion":null,"runner_id":88,"runner_name":"{expected_runner}"}}"#
                ),
            ),
            // 3. Second get_job returns completed/success
            (
                "200 OK",
                format!(
                    r#"{{"id":555,"status":"completed","conclusion":"success","runner_id":88,"runner_name":"{expected_runner}"}}"#
                ),
            ),
            // Same name is insufficient, and a lost job reply does not authorize removal.
            (
                "200 OK",
                format!(
                    r#"{{"id":555,"status":"completed","conclusion":"success","runner_id":99,"runner_name":"{expected_runner}"}}"#
                ),
            ),
            (
                "200 OK",
                format!(
                    r#"{{"id":556,"status":"completed","conclusion":"success","runner_id":88,"runner_name":"{expected_runner}"}}"#
                ),
            ),
            ("500 Internal Server Error", "boom".to_owned()),
            // Unclaimed retry sequence (3x queued) + delete_runner
            (
                "200 OK",
                r#"{"id":555,"status":"queued","conclusion":null,"runner_id":null,"runner_name":null}"#
                    .to_owned(),
            ),
            (
                "200 OK",
                r#"{"id":555,"status":"queued","conclusion":null,"runner_id":null,"runner_name":null}"#
                    .to_owned(),
            ),
            (
                "200 OK",
                r#"{"id":555,"status":"queued","conclusion":null,"runner_id":null,"runner_name":null}"#
                    .to_owned(),
            ),
            ("204 No Content", String::new()),
            // generate-jitconfig succeeds, then container start fails -> delete_runner cleanup
            (
                "201 Created",
                format!(
                    r#"{{"runner":{{"id":89,"name":"{expected_runner}"}},"encoded_jit_config":"aml0"}}"#
                ),
            ),
            ("422 Unprocessable Entity", "busy".to_owned()),
            ("204 No Content", String::new()),
            // The registration may have succeeded but its response is unreadable.
            ("201 Created", "not-json".to_owned()),
        ],
    );

    let runner = Runner::open(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let admitted = coordinator.state.ledger.admit_next().unwrap();
    let declared = wrq_core::JobFile::parse(&job.job_file)
        .unwrap()
        .job(&job.name)
        .unwrap()
        .clone();
    let runner_tree = tempfile::tempdir_in(dir.path()).unwrap();
    let make_req = || RunRequest {
        id: &job.id,
        tree: runner_tree.path(),
        job: &declared,
        cpu_ids: &admitted.cpus,
        tests_pool: admitted.tests_pool.as_ref(),
        args: &[],
        project: &job.source.project,
        worktree: &job.source.worktree,
        owner: None,
    };
    // A runner cannot register even when given the original manager token path.
    assert!(github_launch::start(&runner, &job, make_req(), &admitted, None).is_err());
    let mut execution = job.clone();
    github_launch::prepare(&mut execution).unwrap();
    assert_eq!(bootstrap::recorded::<u64>(&job), Some(88));
    assert!(job.github_ci.as_ref().unwrap().bootstrap.is_none());
    let ci = execution.github_ci.as_ref().unwrap();
    assert!(format!("{ci:?}").contains("<redacted>"));
    assert!(serde_json::to_value(ci).unwrap().get("bootstrap").is_none());
    let (manager_path, config) = bootstrap::strip(&mut execution);
    assert_eq!(manager_path, token);
    let wire = serde_json::to_string(&execution).unwrap();
    assert!(!wire.contains("gh-token"));
    assert!(!wire.contains("aml0"));
    bootstrap::restore(&mut execution, std::path::PathBuf::new(), config);
    execution.tree = runner_tree.path().to_owned();
    let attempt = Forgejo
        .start(&runner, &execution, make_req(), &admitted, None)
        .unwrap();
    assert_eq!(attempt.phase, Phase::Running);
    assert!(!bootstrap::path(&execution).exists());
    let containers = runner.resources(&job.id).unwrap();
    let container = MockEngine::current()
        .unwrap()
        .container_dir(containers.first().unwrap())
        .unwrap();
    assert_eq!(
        fs::read(container.join("tmp/wrq-jit-config")).unwrap(),
        b"aml0"
    );
    let compose = fs::read_to_string(execution.tree.join(&declared.compose)).unwrap();
    assert!(!compose.contains("aml0"));
    assert!(!compose.contains("ghp_test_token_123"));
    assert_eq!(fs::read_dir(&execution.tree).unwrap().count(), 1);
    runner.stop_container_api_proxy(&job.id);

    // Non-ended attempt returns unchanged without calling API.
    let mut running = crate::pool_service_tests::ended_attempt();
    running.phase = Phase::Running;
    running.cleaned = false;
    assert_eq!(
        Forgejo
            .read_outcome(&coordinator.state, &job, running)
            .join()
            .unwrap()
            .unwrap()
            .phase,
        Phase::Running
    );

    // Ended attempt retries in_progress -> completed/success.
    let mut ended = crate::pool_service_tests::ended_attempt();
    ended.phase = Phase::Ended;
    ended.cleaned = true;
    ended.outcome = Some(Outcome::Failed(1));
    let final_attempt = Forgejo
        .read_outcome(&coordinator.state, &job, ended)
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(final_attempt.outcome, Some(Outcome::Passed));

    // A different runner with the same name or another job's success cannot settle ours.
    let mut ambiguous = crate::pool_service_tests::ended_attempt();
    ambiguous.cleaned = true;
    ambiguous.outcome = Some(Outcome::Passed);
    let ambiguous = github_launch::read_outcome(&job, ambiguous)
        .join()
        .unwrap()
        .unwrap();
    assert!(matches!(ambiguous.outcome, Some(Outcome::Error(_))));
    assert_eq!(bootstrap::recorded::<u64>(&job), Some(88));

    // Unclaimed attempt cleans up persisted runner ID and turns exit-0 Passed into Error.
    let mut unclaimed = crate::pool_service_tests::ended_attempt();
    unclaimed.phase = Phase::Ended;
    unclaimed.cleaned = true;
    unclaimed.outcome = Some(Outcome::Passed);
    let unclaimed_res = github_launch::read_outcome(&job, unclaimed)
        .join()
        .unwrap()
        .unwrap();
    assert!(matches!(unclaimed_res.outcome, Some(Outcome::Error(_))));
    assert!(!bootstrap::path(&job).exists());

    // Only the manager can remove a registration after a definitive start failure.
    let mut bad_tree_job = job.clone();
    github_launch::prepare(&mut bad_tree_job).unwrap();
    bad_tree_job.github_ci.as_mut().unwrap().token_file.clear();
    bad_tree_job.tree = dir.path().join("no-such-tree");
    assert!(github_launch::start(&runner, &bad_tree_job, make_req(), &admitted, None).is_err());
    assert_eq!(bootstrap::recorded::<u64>(&job), Some(89));
    assert!(github_launch::prepare(&mut job.clone()).is_err());
    bootstrap::failed_start(&job);
    assert_eq!(bootstrap::recorded::<u64>(&job), Some(89));
    bootstrap::failed_start(&job);
    assert!(!bootstrap::path(&job).exists());

    // A lost registration reply must not allow a second POST or speculative DELETE.
    let mut uncertain = job.clone();
    assert!(github_launch::prepare(&mut uncertain).is_err());
    assert!(uncertain.github_ci.as_ref().unwrap().bootstrap.is_none());
    assert!(bootstrap::path(&job).exists());
    assert!(github_launch::prepare(&mut uncertain).is_err());
    github_launch::cleanup_failed_start(&job);
    assert!(bootstrap::path(&job).exists());

    let mut missing_id = crate::pool_service_tests::ended_attempt();
    missing_id.cleaned = true;
    let missing_id = github_launch::read_outcome(&job, missing_id)
        .join()
        .unwrap()
        .unwrap();
    assert!(matches!(missing_id.outcome, Some(Outcome::Error(_))));

    // Invalid CPU limit fails set_github_ci_policy and stops proxy cleanly.
    execution.github_ci.as_mut().unwrap().cpus = 0;
    assert!(github_launch::start(&runner, &execution, make_req(), &admitted, None).is_err());

    // Missing token turns exit-0 Passed into Error.
    bootstrap::record(&job, &90_u64).unwrap();
    fs::remove_file(&token).unwrap();
    let mut no_tok = crate::pool_service_tests::ended_attempt();
    no_tok.phase = Phase::Ended;
    no_tok.cleaned = true;
    no_tok.outcome = Some(Outcome::Passed);
    let no_tok_res = github_launch::read_outcome(&job, no_tok)
        .join()
        .unwrap()
        .unwrap();
    assert!(matches!(no_tok_res.outcome, Some(Outcome::Error(_))));

    // Missing github_ci returns unchanged.
    let mut plain_job = job.clone();
    plain_job.github_ci = None;
    let mut plain_ended = crate::pool_service_tests::ended_attempt();
    plain_ended.phase = Phase::Ended;
    plain_ended.cleaned = true;
    plain_ended.outcome = Some(Outcome::Passed);
    assert_eq!(
        github_launch::read_outcome(&plain_job, plain_ended)
            .join()
            .unwrap()
            .unwrap()
            .outcome,
        Some(Outcome::Passed)
    );

    let seen = server.join().unwrap();
    assert!(seen[9]
        .0
        .starts_with("DELETE /repos/martynovs/wrq/actions/runners/88 "));
    assert!(seen[11]
        .0
        .starts_with("DELETE /repos/martynovs/wrq/actions/runners/89 "));
    assert_eq!(seen[12].0, seen[11].0);
    assert!(seen[13].0.starts_with("POST "));
    std::env::remove_var("WRQ_CONTAINER_SOCKET");
}
