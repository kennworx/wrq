pub(crate) fn ended_attempt() -> wrq_runner::Attempt {
    serde_json::from_value(serde_json::json!({
        "id":"job-1","host":"0","project_name":"fixture","tree":".","compose":"compose.yml","service":"job",
        "source_project":"test","source_worktree":"/a","cpu_ids":[0],"memory_limit":134_217_728,
        "phase":"Ended","outcome":"Passed","started_ms":1000,"ended_ms":2000,"timeout_ms":5000,"boot_id":"test",
        "outputs":[],"stop_reason":null,"cleaned":false,
        "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
        "last_output_ms":null,"steps":[],"diagnostics":[],"log":[],"omitted":0,"seen":{}
    })).unwrap()
}

mod start_confirmation {
    use std::{
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };

    use crate::{
        pool_service::{request_start_proofs, settle_task},
        runner_transport::{
            ClosedStart, RunnerClient, RunnerReply, RunnerRequest, Runners, CLOSE_START,
        },
        Coordinator, SqliteStore,
    };
    use wrq_core::JobId;
    use wrq_runner::Phase;

    const DEADLINE: u64 = 130_000;
    const OWNER: &str = "original-runner";
    const ID: &str = "job-1";

    fn grant(root: &std::path::Path, capable: bool) -> Coordinator<SqliteStore> {
        let mut coordinator = with_runner(root, capable);
        admit(&mut coordinator);
        coordinator
    }

    fn with_runner(root: &std::path::Path, capable: bool) -> Coordinator<SqliteStore> {
        let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
        let ledger = &mut pool.hosts.get_mut("0").unwrap().ledger;
        let mut config = ledger.config().clone();
        config.admit_by_load.start_confirm_secs = 120;
        ledger.reload(config);
        let mut coordinator = Coordinator::open_pool(
            SqliteStore::open(&root.join("state.sqlite")).unwrap(),
            root.into(),
            pool,
            120_000,
        )
        .unwrap();
        settle_task(
            &mut coordinator,
            "@0",
            Ok(RunnerReply {
                host: Some("0".into()),
                instance: Some(OWNER.into()),
                start_confirmation_fence: capable,
                ..Default::default()
            }),
            10_000,
        )
        .unwrap();
        coordinator
    }

    fn admit(coordinator: &mut Coordinator<SqliteStore>) {
        crate::fixtures::submit(
            coordinator,
            crate::fixtures::container_submission(ID).unwrap(),
            1_000,
        )
        .unwrap();
        let pool = coordinator.state.pool.as_mut().unwrap();
        let placed = pool.admit_selected(|_, _| true).unwrap();
        let ledger = &mut pool.hosts.get_mut("0").unwrap().ledger;
        ledger.commit_start_confirmation(&placed.admission.id, 10_000);
        let job = coordinator.state.jobs.get_mut(ID).unwrap();
        job.phase = Phase::Running;
        job.host = Some("0".into());
        job.record_admission(&placed.admission, None, None);
        crate::start_confirmation::bind_grant(
            ledger,
            job,
            coordinator.start_fence_runners.get("0").map(String::as_str),
        );
    }

    struct Close(Mutex<Option<anyhow::Result<RunnerReply>>>);

    impl RunnerClient for Close {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            assert_eq!(request.verb, CLOSE_START);
            assert_eq!(request.id, ID);
            assert_eq!(request.expected_host.as_deref(), Some("0"));
            assert_eq!(request.start_confirmation_instance.as_deref(), Some(OWNER));
            self.0.lock().unwrap().take().unwrap()
        }
    }

    fn response(state: ClosedStart) -> RunnerReply {
        let mut attempt = crate::pool_service_tests::ended_attempt();
        attempt.cleaned = true;
        if matches!(state, ClosedStart::Running) {
            attempt.phase = Phase::Running;
            attempt.outcome = None;
            attempt.ended_ms = None;
            attempt.cleaned = false;
        }
        RunnerReply {
            host: Some("0".into()),
            instance: Some(OWNER.into()),
            attempt: (!matches!(state, ClosedStart::NotStarted)).then_some(attempt),
            closed_start: Some(state),
            ..Default::default()
        }
    }

    fn attempt_close(
        coordinator: &mut Coordinator<SqliteStore>,
        result: anyhow::Result<RunnerReply>,
    ) -> Vec<String> {
        let remote: Arc<dyn RunnerClient> = Arc::new(Close(Mutex::new(Some(result))));
        let remotes = Runners::from([("0".into(), remote)]);
        request_start_proofs(coordinator, &remotes, DEADLINE - 1);
        assert!(coordinator.start_proofs.is_empty());
        request_start_proofs(coordinator, &remotes, DEADLINE);
        let task = &coordinator.start_proofs[ID].1;
        let start = Instant::now();
        while !task.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(2));
            std::thread::yield_now();
        }
        coordinator.collect_start_proofs(DEADLINE + 1).unwrap()
    }

    #[test]
    fn start_confirmation_deadline_requeues_on_nonstart_and_rejects_late_report() {
        assert_requeues(ClosedStart::NotStarted);
    }

    #[test]
    fn start_confirmation_deadline_requeues_on_cleaned_completion() {
        assert_requeues(ClosedStart::FinishedAndCleanedUp);
    }

    fn assert_requeues(state: ClosedStart) {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = grant(root.path(), true);
        assert_eq!(attempt_close(&mut coordinator, Ok(response(state))), [ID]);
        settle_task(
            &mut coordinator,
            ID,
            Ok(response(ClosedStart::Running)),
            DEADLINE + 2,
        )
        .unwrap();
        assert_eq!(coordinator.state.jobs[ID].phase, Phase::Queued);
        assert_eq!(coordinator.state.jobs[ID].attempt_id(), "job-1-1");
        let pool = coordinator.state.pool.as_mut().unwrap();
        assert!(pool.hosts["0"].ledger.running().is_empty());
        assert_eq!(
            pool.admit_next(|_| true).unwrap().admission.id,
            JobId::new(ID)
        );
    }

    #[test]
    fn start_confirmation_deadline_reconciles_lost_start_reply_without_requeue() {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = grant(root.path(), true);
        assert_eq!(
            attempt_close(&mut coordinator, Ok(response(ClosedStart::Running))),
            [ID]
        );
        let job = &coordinator.state.jobs[ID];
        assert_eq!(job.phase, Phase::Running);
        assert_eq!(job.attempt_id(), ID);
        assert_eq!(
            job.start_confirmation_note().as_deref(),
            Some("start reconciled: runner confirmed the attempt was already running")
        );
        assert!(job.attempt.is_some());
        let pool = coordinator.state.pool.as_mut().unwrap();
        assert_eq!(pool.hosts["0"].ledger.running().len(), 1);
        assert!(pool.admit_next(|_| true).is_none());
        assert!(!pool.hosts["0"]
            .ledger
            .awaits_start_confirmation(&JobId::new(ID)));
    }

    #[test]
    fn start_confirmation_deadline_retains_reservation_without_owning_runner_proof() {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = grant(root.path(), true);
        assert!(attempt_close(&mut coordinator, Err(anyhow::anyhow!("unreachable"))).is_empty());
        let mut wrong_owner = response(ClosedStart::NotStarted);
        wrong_owner.instance = Some("replacement".into());
        assert!(attempt_close(&mut coordinator, Ok(wrong_owner)).is_empty());
        let mut wrong_attempt = response(ClosedStart::FinishedAndCleanedUp);
        wrong_attempt.attempt.as_mut().unwrap().id = "job-1-1".into();
        assert!(attempt_close(&mut coordinator, Ok(wrong_attempt)).is_empty());
        let (release, pending) = std::sync::mpsc::channel();
        let mut pending = Some(pending);
        coordinator.request_start_proofs(DEADLINE, |_, _| {
            let pending = pending.take().unwrap();
            Some(std::thread::spawn(move || {
                pending.recv_timeout(Duration::from_secs(2)).unwrap();
                Err(anyhow::anyhow!("reply lost"))
            }))
        });
        assert!(coordinator
            .collect_start_proofs(DEADLINE + 1)
            .unwrap()
            .is_empty());
        assert!(coordinator.start_proofs.contains_key(ID));
        let mut late = response(ClosedStart::FinishedAndCleanedUp);
        late.closed_start = None;
        settle_task(&mut coordinator, ID, Ok(late), DEADLINE + 1).unwrap();
        request_start_proofs(&mut coordinator, &Runners::new(), DEADLINE + 4_000);
        let job = &coordinator.state.jobs[ID];
        assert_eq!(
            job.fault.as_deref(),
            Some("start not confirmed, waiting for runner proof (4 s)")
        );
        assert_eq!(job.phase, Phase::Running);
        assert_eq!(job.attempt_number, 0);
        assert_eq!(
            coordinator.state.pool.as_ref().unwrap().hosts["0"]
                .ledger
                .running()
                .len(),
            1
        );
        release.send(()).unwrap();
        let (_, task) = coordinator.start_proofs.remove(ID).unwrap();
        assert!(task.join().unwrap().is_err());
    }

    #[test]
    fn start_confirmation_deadline_keeps_host_lost_capacity_until_original_runner_returns() {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = grant(root.path(), true);
        coordinator.contact_tick(DEADLINE).unwrap();
        assert!(matches!(
            coordinator.state.jobs[ID].contact,
            wrq_core::JobContact::LostContact { .. }
        ));
        coordinator.contact_tick(640_000).unwrap();
        assert_eq!(coordinator.state.jobs[ID].phase, Phase::Ended);
        assert!(coordinator.state.jobs[ID].host_lost_cpu_hold);
        assert_eq!(
            coordinator.state.pool.as_ref().unwrap().hosts["0"]
                .ledger
                .running()
                .len(),
            1
        );
        assert_eq!(
            attempt_close(&mut coordinator, Ok(response(ClosedStart::NotStarted))),
            [ID]
        );
        assert!(!coordinator.state.jobs[ID].host_lost_cpu_hold);
        assert_eq!(coordinator.state.jobs[ID].attempt_number, 0);
        assert!(coordinator.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .running()
            .is_empty());
    }

    #[test]
    fn start_confirmation_deadline_older_runner_accepts_ordinary_late_start() {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = grant(root.path(), false);
        let remote: Arc<dyn RunnerClient> = Arc::new(Close(Mutex::new(None)));
        request_start_proofs(
            &mut coordinator,
            &Runners::from([("0".into(), remote)]),
            DEADLINE,
        );
        assert!(coordinator.start_proofs.is_empty());
        assert!(coordinator.state.jobs[ID].fault.is_none());
        let mut reply = response(ClosedStart::Running);
        reply.closed_start = None;
        settle_task(&mut coordinator, ID, Ok(reply), DEADLINE + 1).unwrap();
        assert_eq!(coordinator.state.jobs[ID].attempt_number, 0);
        assert!(coordinator.state.jobs[ID].attempt.is_some());
    }

    #[test]
    fn start_confirmation_deadline_accepts_a_timely_receipt_without_close() {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = grant(root.path(), true);
        let mut reply = response(ClosedStart::Running);
        reply.closed_start = None;
        settle_task(&mut coordinator, ID, Ok(reply), DEADLINE - 1_000).unwrap();
        request_start_proofs(&mut coordinator, &Runners::new(), DEADLINE);
        assert!(!coordinator.start_proof_due(&coordinator.state.jobs[ID], DEADLINE));
        assert!(coordinator.state.jobs[ID].fault.is_none());
    }

    #[test]
    fn confirmed_start_recovers_on_missing_attempt_after_runner_reconfigure() {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = grant(root.path(), true);
        let missing = || {
            Err(anyhow::Error::new(crate::runner_transport::RunnerFault {
                message: "read attempt state: No such file or directory".into(),
                safe_to_release: true,
                start_refused: false,
                host: Some("0".into()),
                instance: Some("reconfigured-runner".into()),
                engine_stalled_secs: None,
            }))
        };
        // While still awaiting start confirmation, an unrefused missing-attempt reply from a new
        // instance must NOT release the fenced start.
        settle_task(&mut coordinator, ID, missing(), DEADLINE - 1_000).unwrap();
        assert_eq!(coordinator.state.jobs[ID].phase, Phase::Running);
        assert_eq!(
            coordinator.state.pool.as_ref().unwrap().hosts["0"]
                .ledger
                .running()
                .len(),
            1
        );

        // Once start is confirmed, the same missing-attempt proof from the host (even with a new
        // runner instance after volume wipe/reconfigure) ends the job and releases its ledger.
        let mut reply = response(ClosedStart::Running);
        reply.closed_start = None;
        settle_task(&mut coordinator, ID, Ok(reply), DEADLINE - 500).unwrap();
        assert!(!coordinator.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .awaits_start_confirmation(&JobId::new(ID)));

        settle_task(&mut coordinator, ID, missing(), DEADLINE).unwrap();
        assert_eq!(coordinator.state.jobs[ID].phase, Phase::Ended);
        assert!(coordinator.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .running()
            .is_empty());
    }

    #[test]
    fn confirmed_fenced_tools_job_recovers_on_missing_attempt_after_runner_reconfigure() {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = grant(root.path(), true);
        {
            let job = coordinator.state.jobs.get_mut(ID).unwrap();
            job.direct_lent_launch_cpus = Some(vec![0, 1]);
            assert!(job.checks_launch_settlement());
        }
        let mut reply = response(ClosedStart::Running);
        reply.closed_start = None;
        reply.lent_create_settled = true;
        settle_task(&mut coordinator, ID, Ok(reply), DEADLINE - 500).unwrap();
        assert!(coordinator.state.jobs[ID].attempt.is_some());
        assert!(!coordinator.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .awaits_start_confirmation(&JobId::new(ID)));

        let missing = Err(anyhow::Error::new(crate::runner_transport::RunnerFault {
            message: "read attempt state: No such file or directory".into(),
            safe_to_release: true,
            start_refused: false,
            host: Some("0".into()),
            instance: Some("reconfigured-runner".into()),
            engine_stalled_secs: None,
        }));
        settle_task(&mut coordinator, ID, missing, DEADLINE).unwrap();
        assert_eq!(coordinator.state.jobs[ID].phase, Phase::Ended);
        assert!(coordinator.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .running()
            .is_empty());
    }

    #[test]
    fn start_confirmation_deadline_restored_legacy_grant_accepts_ordinary_observation() {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = grant(root.path(), true);
        coordinator
            .state
            .jobs
            .get_mut(ID)
            .unwrap()
            .start_confirmation_instance = None;
        let mut reply = response(ClosedStart::Running);
        reply.closed_start = None;
        settle_task(&mut coordinator, ID, Ok(reply), DEADLINE + 1).unwrap();
        let ledger = &coordinator.state.pool.as_ref().unwrap().hosts["0"].ledger;
        assert!(!ledger.awaits_start_confirmation(&JobId::new(ID)));
        assert_eq!(ledger.running().len(), 1);
        assert_eq!(coordinator.state.jobs[ID].attempt_number, 0);
    }

    #[test]
    fn start_confirmation_missed_info_preserves_budget_and_proof_for_the_next_grant() {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = with_runner(root.path(), true);
        settle_task(
            &mut coordinator,
            "@0",
            Err(anyhow::anyhow!("info timed out")),
            11_000,
        )
        .unwrap();
        admit(&mut coordinator);
        let job = &coordinator.state.jobs[ID];
        let ledger = &coordinator.state.pool.as_ref().unwrap().hosts["0"].ledger;
        let mut start = RunnerRequest::new("runner-start", ID);
        crate::start_confirmation::bind_start(
            &mut start,
            job.start_confirmation_instance.clone(),
            ledger.start_confirmation_deadline(&JobId::new(ID)),
            11_000,
        );
        assert_eq!(start.start_confirm_budget_secs, Some(119));
        assert_eq!(start.start_confirmation_instance.as_deref(), Some(OWNER));
        assert_eq!(
            attempt_close(&mut coordinator, Ok(response(ClosedStart::NotStarted))),
            [ID]
        );
    }

    #[test]
    fn start_confirmation_verified_capability_loss_is_not_a_probe_miss() {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = with_runner(root.path(), true);
        settle_task(
            &mut coordinator,
            "@0",
            Ok(RunnerReply {
                host: Some("0".into()),
                instance: Some(OWNER.into()),
                ..Default::default()
            }),
            11_000,
        )
        .unwrap();
        admit(&mut coordinator);
        assert!(coordinator.state.jobs[ID]
            .start_confirmation_instance
            .is_none());
        assert!(!coordinator.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .awaits_start_confirmation(&JobId::new(ID)));
    }

    struct B1ImageCheck;

    impl RunnerClient for B1ImageCheck {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            use crate::image_admission::Check;
            assert_eq!(request.verb, "runner-image-check");
            assert_eq!(request.id, "job-1-1");
            assert!(request.archive.is_some());
            let job = request.job.as_ref().unwrap();
            // B1 validates the nested job ID, then prepares under the request ID.
            assert_eq!(
                job.id, request.id,
                "B1 rejects mismatched image-check identities"
            );
            assert_eq!(
                request.image_probe_job()?.id,
                ID,
                "B2 keeps the stable ID for provenance"
            );
            Ok(RunnerReply {
                host: Some("0".into()),
                instance: Some(OWNER.into()),
                image_check: Some(Check::Ready(wrq_runner::PreparedImages {
                    keys: [("job".into(), "a".repeat(64))].into(),
                    project: request.id.clone(),
                    ..Default::default()
                })),
                ..Default::default()
            })
        }
    }

    #[test]
    fn start_confirmation_proven_retry_can_prepare_images_on_a_b1_runner() {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = grant(root.path(), true);
        assert_eq!(
            attempt_close(&mut coordinator, Ok(response(ClosedStart::NotStarted))),
            [ID]
        );
        let job = &coordinator.state.jobs[ID];
        let remote: Arc<dyn RunnerClient> = Arc::new(B1ImageCheck);
        let remotes = Runners::from([("0".into(), remote)]);
        let (check, _, _) = crate::pool_service::image_probe(
            &remotes,
            Some("0"),
            job,
            None,
            Default::default(),
            None,
        )
        .join()
        .unwrap()
        .unwrap();
        let crate::image_admission::Check::Ready(images) = check else {
            panic!("expected prepared images")
        };
        assert_eq!(images.project, job.attempt_id());
        assert_eq!(images.prepared_by.as_deref(), Some(OWNER));
        assert_eq!(job.id, ID);
    }

    #[test]
    fn start_confirmation_image_probe_checks_the_numbered_identity() {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let coordinator = grant(root.path(), true);
        let job = coordinator.state.jobs[ID].clone();
        let mut request = RunnerRequest::new("runner-image-check", ID);
        assert!(request.image_probe_job().is_err());
        request.job = Some(job);
        assert_eq!(request.image_probe_job().unwrap().id, ID);
        request.job.as_mut().unwrap().attempt_number = 1;
        request.id = "other-1".into();
        assert!(request.image_probe_job().is_err());
        request.id = "job-1-2".into();
        request.job.as_mut().unwrap().id.clone_from(&request.id);
        assert!(request
            .image_probe_job()
            .unwrap_err()
            .to_string()
            .contains("attempt id mismatch"));
        request.id = "-1".into();
        request.job.as_mut().unwrap().id.clone_from(&request.id);
        assert!(request.image_probe_job().is_err());
    }

    #[test]
    fn start_confirmation_deadline_budget_is_remaining_whole_seconds_at_dispatch() {
        let mut request = RunnerRequest::new("runner-placement-prepare", ID);
        crate::start_confirmation::bind_start(
            &mut request,
            Some(OWNER.into()),
            Some(DEADLINE),
            11_001,
        );
        assert_eq!(request.start_confirm_budget_secs, Some(118));
        assert_eq!(request.start_confirm_deadline_ms, Some(DEADLINE));
        assert_eq!(request.start_confirmation_instance.as_deref(), Some(OWNER));
    }
}

#[test]
fn foreign_tools_probe_needs_launch_proof_even_outside_the_lent_pool() {
    foreign_tools_launch_settlement(None);
}

#[test]
fn foreign_tools_pre_launch_refusal_releases_the_reservation() {
    foreign_tools_launch_settlement(Some(false));
}

#[test]
fn foreign_tools_pre_launch_refusal_under_image_reservation_releases() {
    foreign_tools_launch_settlement(Some(true));
}

fn foreign_tools_launch_settlement(refusal: Option<bool>) {
    use crate::runner_transport::{runner_result, RunnerReply};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-1").unwrap(),
        1000,
    )
    .unwrap();
    let placed = coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("0".into());
    job.phase = wrq_runner::Phase::Running;
    job.cpu_ids.clone_from(&placed.admission.cpus);
    job.job_file.push_str("\noutputs=['logs', 'logs/child']\nimage='minimal'\ntools=true\n[images.minimal]\ndockerfile='Dockerfile'\n");
    assert!(job.direct_lent_launch_cpus.is_none());
    let request = crate::pool_service::observing(
        &coordinator,
        "runner-poll",
        &coordinator.state.jobs["job-1"],
    )
    .unwrap();
    assert!(request.check_lent_create);
    assert_eq!(request.expected_host.as_deref(), Some("0"));
    let absent = || RunnerReply {
        host: Some("0".into()),
        error: Some("overlapping outputs".into()),
        safe_to_release: true,
        ..Default::default()
    };
    crate::pool_service::settle_task(
        &mut coordinator,
        "job-1",
        runner_result("runner-poll", absent()),
        2000,
    )
    .unwrap();
    assert_ne!(
        coordinator.state.jobs["job-1"].phase,
        wrq_runner::Phase::Ended
    );
    if let Some(fenced) = refusal {
        use crate::runner_service_tests::respond_to;
        use crate::runner_transport::RunnerRequest;
        use base64::Engine;
        let _fake = wrq_runner::MockEngine::install();
        let run_root = root.path().join("runner");
        let runner = wrq_runner::Runner::open(
            run_root.join("attempts"),
            wrq_runner::RunnerConfig {
                host: "0".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let job = &coordinator.state.jobs["job-1"];
        let mut start = RunnerRequest::new("runner-start", &job.id);
        start.archive = Some(
            base64::engine::general_purpose::STANDARD
                .encode(std::fs::read(job.tree.with_extension("tar.gz")).unwrap()),
        );
        start.job = Some(job.clone());
        start.admission = Some(placed.admission);
        if fenced {
            std::env::set_var("WRQ_IMAGE_FENCE_DIR", &run_root);
            let mut reserve = RunnerRequest::new("runner-images-reserve", &job.id);
            reserve.image_reservation = Some("epoch".into());
            reserve.expected_host = Some("0".into());
            assert!(respond_to(&run_root, &runner, &reserve).error.is_none());
            start.bind_image_reservation(reserve.image_reservation);
            start.expected_host = reserve.expected_host;
        }
        let reply = respond_to(&run_root, &runner, &start);
        assert!(
            reply
                .error
                .as_deref()
                .is_some_and(|message| message.contains("overlaps another declared output")),
            "{reply:?}"
        );
        assert!(reply.safe_to_release);
        assert!(!runner.directory("job-1").exists());
        crate::pool_service::settle_task(
            &mut coordinator,
            "job-1",
            runner_result(&start.verb, reply),
            2000,
        )
        .unwrap();
        assert_eq!(
            coordinator.state.jobs["job-1"].phase,
            wrq_runner::Phase::Ended
        );
        assert!(coordinator.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .running()
            .is_empty());
        return;
    }
    let mut attempt = ended_attempt();
    attempt.outcome = Some(wrq_runner::Outcome::Error(
        "probe removal unanswered".into(),
    ));
    attempt.cleaned = true;
    for proof in [false, true] {
        crate::pool_service::settle_task(
            &mut coordinator,
            "job-1",
            Ok(RunnerReply {
                host: Some("0".into()),
                attempt: Some(attempt.clone()),
                lent_create_settled: proof,
                ..Default::default()
            }),
            2000,
        )
        .unwrap();
        assert_eq!(
            coordinator.state.jobs["job-1"].phase == wrq_runner::Phase::Ended,
            proof
        );
    }
}

#[test]
fn host_pool_admission_uses_profiles_and_host_settings() {
    use crate::sample_store::SampleStore;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_history]\ncpu=true\ncpu_profile=true\ncpu_history_attempts=1\ncpu_min_attempts=1\ncpu_profile_horizon_secs=10\n").unwrap();
    pool.hosts.get_mut("0").unwrap().ledger.reload(config);
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-1").unwrap(),
        1000,
    )
    .unwrap();
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("0".into());
    job.phase = wrq_runner::Phase::Running;
    let mut attempt = ended_attempt();
    attempt.phase = wrq_runner::Phase::Running;
    attempt.started_ms = 0;
    job.attempt = Some(crate::AttemptStatus::from(&attempt));
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-2").unwrap(),
        2000,
    )
    .unwrap();
    let key = crate::run_figures::FiguresKey::Container {
        project: "test".into(),
        job: "gate".into(),
    };
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        let figures = crate::run_figures::RunFigures {
            cpu_mean: 1.0,
            cpu_median: 1.0,
            cpu_p90: 1.0,
            cpu_peak: 1.0,
            memory_peak: 0,
            throttled_usec: 0,
            contended_share: None,
            frozen_usec: 0,
            memory_summed: false,
        };
        store
            .save_figures("old", 0, Some(&key), "passed", 1, &figures)
            .unwrap();
        store
            .store_profile("old", 0, &[Some(0.9), Some(0.1)])
            .unwrap();
    }
    let runner = std::sync::Arc::new(Retaining(std::sync::Mutex::default()));
    let remotes: crate::runner_transport::Runners = [("0".to_owned(), runner as _)].into();
    let mut tasks = crate::pool_service::Tasks::new();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 0).unwrap();
    assert_eq!(
        coordinator.state.jobs["job-2"].phase,
        wrq_runner::Phase::Queued
    );
    for (_, task) in std::mem::take(&mut tasks) {
        task.join().unwrap().unwrap();
    }
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 10_000).unwrap();
    assert_eq!(
        coordinator.state.jobs["job-2"].phase,
        wrq_runner::Phase::Running
    );
    assert_eq!(coordinator.state.jobs["job-2"].host.as_deref(), Some("0"));
    for (_, task) in tasks {
        task.join().unwrap().unwrap();
    }
}

#[test]
fn scratch_directory_survives_observation_and_old_records_parse() {
    let mut attempt = ended_attempt();
    attempt.phase = wrq_runner::Phase::Running;
    attempt.scratch_dir = Some("/srv/ci/scratch/instance/project/job".into());
    let status = crate::AttemptStatus::from(&attempt);
    let value = serde_json::to_value(&status).unwrap();
    assert_eq!(value["scratch_dir"], "/srv/ci/scratch/instance/project/job");
    attempt.phase = wrq_runner::Phase::Ended;
    attempt.cleaned = true;
    assert!(crate::AttemptStatus::from(&attempt).scratch_dir.is_none());
    attempt.phase = wrq_runner::Phase::Running;
    attempt.scratch_dir = None;
    assert!(crate::AttemptStatus::from(&attempt).scratch_dir.is_none());
    let mut old = value;
    old.as_object_mut().unwrap().remove("scratch_dir");
    assert!(serde_json::from_value::<crate::AttemptStatus>(old)
        .unwrap()
        .scratch_dir
        .is_none());
}

#[test]
fn unchanged_pool_reopen_does_not_save() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let open = || {
        crate::Coordinator::open_pool(
            crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            crate::pool_config_tests::pool(&["linux/amd64"]),
            120_000,
        )
        .unwrap()
    };
    drop(open());
    let mut coordinator = open();
    assert_eq!(
        coordinator.store.line(None),
        "saves=0 bytes=na state_json_bytes=0 by=none"
    );
}

#[test]
fn pool_host_volume_changes_are_saved_on_next_tick() {
    use crate::Store;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    coordinator.store.line(None);
    let reply = crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        volumes: ["data".into()].into_iter().collect(),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), 1).unwrap();
    coordinator.save_when_due(false, 2).unwrap();
    let saved = coordinator.store.load().unwrap().unwrap();
    assert!(saved.pool.unwrap().hosts["0"].volumes.contains("data"));
}

#[test]
fn empty_pool_tick_does_not_save() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    coordinator.store.line(None);
    crate::pool_service::tick(
        &mut coordinator,
        &crate::runner_transport::Runners::new(),
        &mut std::collections::BTreeMap::new(),
        1,
    )
    .unwrap();
    assert_eq!(
        coordinator.store.line(None),
        "saves=0 bytes=na state_json_bytes=0 by=none"
    );
}

#[test]
fn pool_socket_answers_a_queued_request() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    struct Logs;
    impl crate::runner_transport::RunnerClient for Logs {
        fn call(
            &self,
            _: &crate::runner_transport::RunnerRequest,
        ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
            Ok(crate::runner_transport::RunnerReply::default())
        }
    }
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let snapshots = crate::http::ListSnapshots::shared("0");
    let (client, socket) = UnixStream::pair().unwrap();
    let request = crate::Request::new("ls");
    crate::pool_service::respond_socket(
        &mut coordinator,
        &crate::runner_transport::Runners::new(),
        socket,
        &request,
        &snapshots,
    );
    let mut line = String::new();
    BufReader::new(client).read_line(&mut line).unwrap();
    let response: crate::Response = serde_json::from_str(&line).unwrap();
    assert!(response.error.is_none());

    let mut submit = crate::Request::new("submit");
    submit.submission = Some(crate::coordinator_tests::submission());
    coordinator.handle(&submit, 1).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("0".into());
    job.attempt = Some((&ended_attempt()).into());
    let mut request = crate::Request::new("wait");
    request.id = Some("job-1".into());
    let mut remotes = crate::runner_transport::Runners::new();
    remotes.insert("0".into(), std::sync::Arc::new(Logs));
    let (client, socket) = UnixStream::pair().unwrap();
    let reader = std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        line
    });
    crate::pool_service::respond_socket(&mut coordinator, &remotes, socket, &request, &snapshots);
    let line = reader.join().unwrap();
    let response: crate::Response = serde_json::from_str(&line).unwrap();
    assert!(response.error.is_none(), "{line}");
}

#[test]
fn pool_observes_restart_outcome_with_waiting_and_paused_jobs() {
    use crate::Store;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let open = || {
        crate::Coordinator::open_pool(
            crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            crate::pool_config_tests::pool(&["linux/amd64"]),
            120_000,
        )
        .unwrap()
    };
    let mut coordinator = open();
    let mut request = crate::Request::new("submit");
    let mut submission = crate::coordinator_tests::submission();
    submission.lease = None;
    request.submission = Some(submission.clone());
    coordinator.handle(&request, 0).unwrap();
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .unwrap();
    let running = coordinator.state.jobs.get_mut("job-1").unwrap();
    running.host = Some("0".into());
    running.phase = wrq_runner::Phase::Running;
    submission.id = "waiting".into();
    request.submission = Some(submission);
    coordinator.handle(&request, 0).unwrap();
    let tla = crate::coordinator_tests::tla_submission();
    let paused_id = tla.id.clone();
    request.submission = Some(tla);
    coordinator.handle(&request, 0).unwrap();
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .withdraw(&wrq_core::JobId::new(&paused_id));
    let paused = coordinator.state.jobs.get_mut(&paused_id).unwrap();
    paused.host = Some("0".into());
    paused.phase = wrq_runner::Phase::Paused;
    paused.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
    paused.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: paused_id.clone(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    coordinator.store.save(&coordinator.state).unwrap();
    drop(coordinator);
    let mut coordinator = open();
    let mut attempt = ended_attempt();
    attempt.outcome = Some(wrq_runner::Outcome::Error(
        "interrupted by a host restart".into(),
    ));
    attempt.cleaned = true;
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    assert_eq!(
        coordinator.state.jobs["job-1"].outcome,
        Some(wrq_runner::Outcome::Error(
            "interrupted by a host restart".into()
        ))
    );
    assert_eq!(
        coordinator.state.jobs[&paused_id].phase,
        wrq_runner::Phase::Paused
    );
    assert!(coordinator.state.jobs[&paused_id].checkpoint.is_some());
    let next = coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .unwrap();
    assert_eq!(next.admission.id, wrq_core::JobId::new("waiting"));
}

#[test]
fn runner_live_attempts_include_only_active_jobs_on_the_host() {
    use std::collections::BTreeSet;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::coordinator_tests::submission());
    coordinator.handle(&request, 0).unwrap();
    let template = coordinator.state.jobs["job-1"].clone();
    coordinator.state.jobs.clear();
    for (id, phase, host) in [
        ("running", wrq_runner::Phase::Running, "0"),
        ("stopping", wrq_runner::Phase::Stopping, "0"),
        ("queued", wrq_runner::Phase::Queued, "0"),
        ("paused", wrq_runner::Phase::Paused, "0"),
        ("ended", wrq_runner::Phase::Ended, "0"),
        ("other", wrq_runner::Phase::Running, "1"),
    ] {
        let mut job = template.clone();
        job.id = id.into();
        job.host = Some(host.into());
        job.phase = phase;
        coordinator.state.jobs.insert(id.into(), job);
    }
    coordinator
        .state
        .jobs
        .get_mut("running")
        .unwrap()
        .attempt_number = 2;
    assert_eq!(
        crate::pool_service::runner_live_attempts(&coordinator, "0"),
        BTreeSet::from(["running-2".into(), "stopping".into()])
    );
    assert_eq!(
        crate::pool_service::runner_live_attempts(&coordinator, "1"),
        BTreeSet::from(["other".into()])
    );
}

#[test]
fn pool_cache_expiration_is_repeatable_and_preserves_logs_if_publication_fails() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let attempt = ended_attempt();
    crate::pool_service::cache(root.path(), &attempt, false).unwrap();
    let attempts = root.path().join("attempts");
    let expired = attempts.join("expired/job-1");
    std::fs::create_dir_all(&expired).unwrap();
    crate::pool_service::cache(root.path(), &attempt, true).unwrap_err();
    assert!(
        wrq_runner::attempt_version_readonly(&attempts, "job-1").is_some(),
        "failed expiration must preserve the previous log snapshot"
    );
    std::fs::remove_dir(&expired).unwrap();
    crate::pool_service::cache(root.path(), &attempt, true).unwrap();
    crate::pool_service::cache(root.path(), &attempt, true).unwrap();
    assert!(wrq_runner::attempt_version_readonly(&attempts, "job-1").is_none());
    let saved: wrq_runner::Attempt =
        serde_json::from_slice(&std::fs::read(expired).unwrap()).unwrap();
    assert_eq!(saved.outcome, Some(wrq_runner::Outcome::Passed));
}

#[test]
fn pool_retention_refresh_cannot_undo_paused_job_cancellation_after_restart() {
    use crate::Store;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let store = crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        store,
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::coordinator_tests::tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 0).unwrap();
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.host = Some("0".into());
    job.phase = wrq_runner::Phase::Paused;
    job.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
    job.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: job.attempt_id(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    coordinator.store.save(&coordinator.state).unwrap();

    let checkpoint = coordinator.state.jobs[&id].checkpoint.clone();
    let mut cancel = crate::Request::new("cancel");
    cancel.id = Some(id.clone());
    coordinator.handle(&cancel, 10).unwrap();
    coordinator.state.jobs.remove(&id).unwrap();
    let mut attempt = ended_attempt();
    attempt.id.clone_from(&id);
    attempt.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
    attempt.checkpoint = checkpoint;
    crate::pool_service::observe_retention(
        &coordinator,
        &id,
        Ok(crate::runner_transport::RunnerReply {
            attempt: Some(attempt),
            expired: true,
            ..Default::default()
        }),
    );
    assert!(root.path().join("attempts/expired").join(&id).is_file());
    drop(coordinator);

    let reopened = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    assert_eq!(reopened.state.jobs[&id].phase, wrq_runner::Phase::Ended);
    assert_eq!(
        reopened.state.jobs[&id].outcome,
        Some(wrq_runner::Outcome::Cancelled)
    );
    assert!(reopened.state.jobs[&id].checkpoint.is_none());
}

#[test]
fn pool_retention_refresh_bounds_keyed_reads_and_skips_a_corrupt_row() {
    use crate::{
        pool_service::{observe_retention, refresh, Tasks},
        runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners},
        Store as _,
    };
    use std::sync::Arc;

    struct Expiring;
    impl RunnerClient for Expiring {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            let mut reply = RunnerReply::default();
            if request.verb == "runner-recover" {
                let mut attempt = crate::pool_service_tests::ended_attempt();
                attempt.id.clone_from(&request.id);
                reply.attempt = Some(attempt);
                reply.expired = true;
            }
            Ok(reply)
        }
    }

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut template = coordinator.state.jobs.remove("job-1").unwrap();
    template.host = Some("0".into());
    template.phase = wrq_runner::Phase::Ended;
    let mut attempt = ended_attempt();
    template.attempt = Some((&attempt).into());
    for n in 0..34 {
        let id = format!("retained-{n:02}");
        let mut job = template.clone();
        job.id.clone_from(&id);
        attempt.id.clone_from(&id);
        crate::pool_service::cache(root.path(), &attempt, false).unwrap();
        coordinator.state.jobs.insert(id, job);
    }
    coordinator.store.save(&coordinator.state).unwrap();
    let db = rusqlite::Connection::open(root.path().join("state.sqlite")).unwrap();
    db.execute("UPDATE ended_jobs SET json='{}' WHERE id='retained-00'", [])
        .unwrap();

    let remotes = Runners::from([("0".into(), Arc::new(Expiring) as Arc<dyn RunnerClient>)]);
    let mut tasks = Tasks::new();
    refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    assert!(!tasks.contains_key("~retained-00"));
    assert!(tasks.contains_key("~retained-01"));
    assert!(!tasks.contains_key("~retained-33"));
    assert_eq!(tasks.keys().filter(|id| id.starts_with('~')).count(), 31);
    // While the first batch is outstanding, only its one free slot can be used.
    refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    assert!(tasks.contains_key("~retained-32"));
    refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    assert!(!tasks.contains_key("~retained-33"));
    for (id, task) in std::mem::take(&mut tasks) {
        let reply = task.join().unwrap();
        if let Some(id) = id.strip_prefix('~') {
            observe_retention(&coordinator, id, reply);
        }
    }
    assert!(root.path().join("attempts/expired/retained-01").is_file());

    refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    assert!(tasks.contains_key("~retained-33"));
    for task in tasks.into_values() {
        task.join().unwrap().unwrap();
    }
}

#[test]
fn pool_retention_refresh_schedules_paused_log_snapshots() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::coordinator_tests::submission());
    coordinator.handle(&request, 0).unwrap();
    let mut attempt = ended_attempt();
    attempt.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
    let checkpoint = wrq_runner::Checkpoint {
        attempt: attempt.id.clone(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    };
    attempt.checkpoint = Some(checkpoint.clone());
    crate::pool_service::cache(root.path(), &attempt, false).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("0".into());
    job.phase = wrq_runner::Phase::Paused;
    job.outcome = attempt.outcome.clone();
    job.checkpoint = Some(checkpoint.clone());
    job.attempt = Some((&attempt).into());

    assert_eq!(
        crate::pool_service::retention_targets(&coordinator),
        ["job-1"]
    );
    crate::pool_service::observe_retention(
        &coordinator,
        "job-1",
        Err(anyhow::anyhow!("runner unavailable")),
    );
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Running;
    assert_eq!(
        crate::pool_service::retention_targets(&coordinator),
        Vec::<String>::new()
    );
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Paused;
    crate::pool_service::observe_retention(
        &coordinator,
        "job-1",
        Ok(crate::runner_transport::RunnerReply {
            attempt: Some(attempt),
            expired: true,
            ..Default::default()
        }),
    );
    assert_eq!(
        coordinator.state.jobs["job-1"].phase,
        wrq_runner::Phase::Paused
    );
    assert_eq!(coordinator.state.jobs["job-1"].checkpoint, Some(checkpoint));
}

#[test]
fn pool_checkpoint_references_retire_after_resume_success_and_cancel() {
    for cancel in [false, true] {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = crate::Coordinator::open_pool(
            crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            crate::pool_config_tests::pool(&["linux/amd64"]),
            120_000,
        )
        .unwrap();
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::coordinator_tests::tla_submission());
        let id = request.submission.as_ref().unwrap().id.clone();
        coordinator.handle(&request, 0).unwrap();
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.host = Some("0".into());
        job.phase = wrq_runner::Phase::Paused;
        job.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
        job.checkpoint = Some(wrq_runner::Checkpoint {
            attempt: job.attempt_id(),
            recovery: wrq_runner::Recovery {
                cpus: 1,
                fingerprint: None,
            },
        });
        assert_eq!(
            crate::pool_service::runner_checkpoint_refs(&coordinator, "0"),
            std::collections::BTreeSet::from([id.clone()])
        );
        assert_eq!(
            crate::pool_service::retired_attempts(&coordinator, "0"),
            std::collections::BTreeSet::new()
        );
        assert_eq!(
            crate::pool_service::retired_attempts(&coordinator, "other"),
            std::collections::BTreeSet::new()
        );
        {
            let job = coordinator.state.jobs.get_mut(&id).unwrap();
            job.phase = wrq_runner::Phase::Running;
            job.checkpoint = None;
        }
        assert_eq!(
            crate::pool_service::runner_checkpoint_refs(&coordinator, "0"),
            std::collections::BTreeSet::from([id.clone()]),
            "unobserved running attempts remain protected"
        );
        assert_eq!(
            crate::pool_service::retired_attempts(&coordinator, "0"),
            std::collections::BTreeSet::new()
        );
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.phase = wrq_runner::Phase::Paused;
        job.checkpoint = Some(wrq_runner::Checkpoint {
            attempt: id.clone(),
            recovery: wrq_runner::Recovery {
                cpus: 1,
                fingerprint: None,
            },
        });

        if cancel {
            coordinator.cancel(&id, 1).unwrap();
        } else {
            let mut attempt = crate::pool_service_tests::ended_attempt();
            attempt.id.clone_from(&id);
            attempt.host = "0".into();
            attempt.outcome = Some(wrq_runner::Outcome::Passed);
            attempt.cleaned = true;
            coordinator.observed(&id, Ok(attempt), false).unwrap();
        }
        assert!(crate::pool_service::runner_checkpoint_refs(&coordinator, "0").is_empty());
        coordinator.state.jobs.get_mut(&id).unwrap().attempt_number = 1;
        assert_eq!(
            crate::pool_service::retired_attempts(&coordinator, "0"),
            std::collections::BTreeSet::from([id.clone(), format!("{id}-1")])
        );
    }
}

#[test]
fn pool_tick_cancels_expired_foreground_jobs_before_admission() {
    use crate::Store;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        1,
    )
    .unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::coordinator_tests::submission());
    coordinator.handle(&request, 0).unwrap();
    let mut tasks = std::collections::BTreeMap::new();
    crate::pool_service::tick(
        &mut coordinator,
        &std::collections::BTreeMap::new(),
        &mut tasks,
        1,
    )
    .unwrap();
    assert!(
        tasks.is_empty(),
        "an expired lease must never start a runner operation"
    );
    assert_eq!(
        coordinator.state.jobs["job-1"].outcome,
        Some(wrq_runner::Outcome::Cancelled)
    );
    assert_eq!(coordinator.state.waiting_ids(), []);
    assert_eq!(
        coordinator.store.load().unwrap().unwrap().jobs["job-1"].outcome,
        Some(wrq_runner::Outcome::Cancelled)
    );
}

#[test]
fn pool_image_probe_waits_for_a_committed_host_pin() {
    use crate::runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners};
    use crate::Store;
    use std::{
        collections::BTreeMap,
        sync::{mpsc, Arc},
        time::Duration,
    };

    struct Probe(mpsc::Sender<String>, std::sync::Mutex<mpsc::Receiver<()>>);
    impl RunnerClient for Probe {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            self.0.send(request.verb.clone()).unwrap();
            self.1
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))?;
            Ok(RunnerReply::default())
        }
    }

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("state.sqlite");
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&path).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]),
        120_000,
    )
    .unwrap();
    let now = 610_001;
    let ledger = &mut coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger;
    ledger.reload(wrq_core::HostConfig::parse(
        "lend_tla_as_pool=true\n[cpus]\ngeneral=[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]\ntla=[16,17,18,19,20,21,22,23,24,25,26,27]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true",
    ).unwrap());
    // Tests has only 5.6 CPUs of room; the aged 8-CPU head fits the quiet lent pool.
    ledger.observe_cpu_loads(
        (0..28)
            .map(|cpu| (cpu, [if cpu < 16 { 50.0 } else { 0.0 }; 2]))
            .collect(),
        now,
    );
    let mut request = crate::Request::new("submit");
    let mut submission = crate::coordinator_tests::submission();
    submission.job_file = submission.job_file.replace("cpus=1", "cpus=8");
    submission.lease = None;
    submission.archive =
        crate::archive_tests::archive_files(&[("compose.yml", "services: {job: {build: .}}")]);
    let id = wrq_core::JobId::new(&submission.id);
    request.submission = Some(submission);
    assert!(coordinator.handle(&request, 0).unwrap().error.is_none());
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_pin BEFORE UPDATE ON state BEGIN SELECT RAISE(ABORT, 'pin save refused'); END;").unwrap();
    let (send, receive) = mpsc::channel();
    let (release, pending) = mpsc::channel();
    let remotes: Runners =
        BTreeMap::from([("0".into(), Arc::new(Probe(send, pending.into())) as _)]);
    let mut tasks = BTreeMap::new();
    let error = crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, now).unwrap_err();
    assert!(format!("{error:#}").contains("pin save refused"));
    assert_eq!(
        receive.recv_timeout(Duration::from_millis(500)),
        Err(mpsc::RecvTimeoutError::Timeout)
    );
    assert_eq!(
        coordinator
            .store
            .load()
            .unwrap()
            .unwrap()
            .pool
            .unwrap()
            .pinned_host(&id),
        None
    );
    db.execute_batch("DROP TRIGGER refuse_pin").unwrap();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, now + 1).unwrap();
    assert_eq!(
        receive.recv_timeout(Duration::from_secs(2)).unwrap(),
        "runner-image-check"
    );
    assert_eq!(
        coordinator
            .store
            .load()
            .unwrap()
            .unwrap()
            .pool
            .unwrap()
            .pinned_host(&id),
        None
    );
    let saved = coordinator.saved_ms;
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, now + 2).unwrap();
    let state = &mut coordinator.state;
    let input = state.host_view_input();
    let expected = "waiting for first image check";
    assert_eq!(
        crate::http_views::host(&input, "0")["waiting"][0]["why"],
        expected
    );
    assert_ne!(
        crate::http_views::host(&input, "1")["waiting"][0]["why"],
        expected
    );
    let view = crate::jobs::ListViewCache::default().publish(state, "0");
    let waits = &view.waiting["job-1"];
    assert_eq!(waits[0].full, expected);
    assert_ne!(waits[1].full, expected);
    assert!(view.head_waiting.as_deref().unwrap().contains(expected));
    let (_, detail) = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "0")
        .unwrap()
        .parity_detail_at(state, &view, "job-1", now + 2)
        .unwrap();
    let reason = detail["waiting_for"].as_str().unwrap();
    assert!(
        reason.contains("waiting for first image check on 0"),
        "{reason}"
    );
    assert!(!reason.contains("pinned to 0"), "{reason}");
    assert_eq!(
        coordinator.saved_ms, saved,
        "the in-flight probe is not another urgent save"
    );
    release.send(()).unwrap();
}

#[test]
fn pool_follow_up_probe_delivers_success_after_a_docker_timeout() {
    pool_follow_up_after_docker_timeout(false, false);
}

#[test]
fn pool_follow_up_probe_delivers_the_second_named_docker_timeout() {
    pool_follow_up_after_docker_timeout(true, false);
}

#[test]
fn pool_follow_up_probe_delivers_project_claim_after_a_create_timeout() {
    pool_follow_up_after_docker_timeout(false, true);
}

#[test]
fn pool_follow_up_probe_delivers_the_second_named_project_create_timeout() {
    pool_follow_up_after_docker_timeout(true, true);
}

fn pool_follow_up_after_docker_timeout(twice: bool, claim: bool) {
    use crate::{
        image_admission::Check,
        runner_transport::{Remote, RunnerFault, RunnerReply, RunnerRequest, Runners},
    };
    use std::{fs, os::unix::fs::PermissionsExt, sync::Arc};

    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let bin = root.path().join("shim-bin");
    fs::create_dir_all(&bin).unwrap();
    let old_path = std::env::var_os("PATH");
    let mut paths = vec![bin.clone()];
    if let Some(ref old) = old_path {
        paths.extend(std::env::split_paths(old));
    }
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let id = "job-1";
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission(id).unwrap(),
        0,
    )
    .unwrap();
    let mut images = wrq_runner::PreparedImages {
        project: "wrq-job".into(),
        ..Default::default()
    };
    let name = if claim {
        images.keys.insert("job".into(), "a".repeat(64));
        "docker volume create wrq-job: still running after 600s"
    } else {
        "docker image inspect: still running after 10s"
    };
    let reply = RunnerReply {
        host: Some("0".into()),
        version: wrq_core::PROTOCOL_VERSION,
        image_check: (!twice).then(|| Check::Ready(images.clone())),
        error: twice.then(|| name.into()),
        ..Default::default()
    };
    let reply_path = root.path().join("reply");
    let request_path = root.path().join("request");
    fs::write(&reply_path, serde_json::to_vec(&reply).unwrap()).unwrap();
    // Model the exec deadline without waiting for real Docker bounds. The project claim
    // follows image readiness; even a successful retry can reply well after the first 600 s.
    let duration = match (claim, twice) {
        (false, false) => 11,
        (false, true) => 21,
        (true, false) => 650,
        (true, true) => 1_250,
    };
    for (program, script) in [
        (
            "timeout",
            format!("#!/bin/sh\n[ \"$1\" -ge {duration} ] || exit 124\nshift\nexec \"$@\"\n"),
        ),
        (
            "docker",
            format!(
                "#!/bin/sh\ncat > '{}'\ncat '{}'\n",
                request_path.display(),
                reply_path.display()
            ),
        ),
    ] {
        let path = bin.join(program);
        fs::write(&path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let remotes: Runners = [(
        "0".into(),
        Arc::new(Remote {
            context: "fake".into(),
            container: "runner".into(),
        }) as _,
    )]
    .into();
    for reservation in [None, Some("reservation".into())] {
        let result = crate::pool_service::image_probe(
            &remotes,
            Some("0"),
            &coordinator.state.jobs[id],
            Some(images.clone()),
            Default::default(),
            reservation,
        )
        .join()
        .unwrap();
        if twice {
            let error = result.unwrap_err().downcast::<RunnerFault>().unwrap();
            assert_eq!(error.message, name);
        } else {
            assert!(
                matches!(result.unwrap().0, Check::Ready(ready) if ready.project == images.project)
            );
        }
        let request: RunnerRequest =
            serde_json::from_slice(&fs::read(&request_path).unwrap()).unwrap();
        assert!(request.images.is_some() && request.archive.is_none());
    }
}

#[test]
fn pool_named_image_waiter_keeps_its_failed_generation_across_a_miss() {
    use crate::image_admission::{self, Check};
    use crate::runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners};
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };
    use wrq_runner::{BuildFailure, BuildProgress, Outcome, PreparedImages};

    #[derive(Default)]
    struct Probe(Mutex<usize>);
    impl RunnerClient for Probe {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            let mut reply = RunnerReply {
                host: Some("0".into()),
                ..Default::default()
            };
            if request.verb != "runner-image-check" {
                return Ok(reply);
            }
            let mut polls = self.0.lock().unwrap();
            let prepared = |generation| -> PreparedImages {
                serde_json::from_value(serde_json::json!({
                    "project":"wrq-checker", "keys":{"job":"v1"},
                    "base":{"service":"job","image":"localhost/checker:v1","generation":generation}
                }))
                .unwrap()
            };
            let waiting = |generation| {
                Check::Building(
                    prepared(generation),
                    BuildProgress {
                        elapsed: Duration::ZERO,
                        idle: Duration::ZERO,
                        process_running: true,
                    },
                )
            };
            reply.image_check = Some(if request.id == "new-checker" {
                assert_eq!(request.images.is_none(), request.archive.is_some());
                waiting(2)
            } else {
                *polls += 1;
                if *polls == 1 {
                    assert!(request.archive.is_some());
                    waiting(1)
                } else if *polls == 2 {
                    assert!(request.images.is_some());
                    anyhow::bail!("lost readiness reply");
                } else if request.images.as_ref().is_some_and(|images| {
                    serde_json::to_value(images).unwrap()["base"]["generation"] == 1
                }) && request.archive.is_none()
                {
                    Check::Failed(BuildFailure {
                        message: "image build failed: transient fetch".into(),
                        tail: vec!["transient fetch".into()],
                    })
                } else {
                    waiting(2)
                }
            });
            Ok(reply)
        }
    }

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let submit = |coordinator: &mut crate::Coordinator<_>, id| {
        let mut request = crate::Request::new("submit");
        let mut submission = crate::fixtures::container_submission(id).unwrap();
        submission.lease = None;
        submission
            .job_file
            .push_str("\nimage='checker'\n[images.checker]\ndockerfile='Dockerfile'\n");
        submission.archive = crate::archive_tests::archive_files(&[
            ("compose.yml", "services: {job: {image: alpine}}"),
            ("Dockerfile", "FROM alpine\n"),
        ]);
        request.submission = Some(submission);
        assert!(coordinator.handle(&request, 0).unwrap().error.is_none());
    };
    let probe = Arc::new(Probe::default());
    let remotes: Runners = BTreeMap::from([("0".into(), Arc::clone(&probe) as _)]);
    let mut tasks = BTreeMap::new();
    submit(&mut coordinator, "old-checker");
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut submitted = false;
    loop {
        if *probe.0.lock().unwrap() >= 2 && !submitted {
            submit(&mut coordinator, "new-checker");
            submitted = true;
        }
        crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 1).unwrap();
        let old = &coordinator.state.jobs["old-checker"];
        if let Some(outcome) = &old.outcome {
            assert_eq!(
                outcome,
                &Outcome::Error("image build failed: transient fetch".into())
            );
            assert_eq!(
                image_admission::failure_page(root.path(), old, 0)
                    .unwrap()
                    .lines[0]
                    .text,
                "transient fetch"
            );
            assert!(coordinator.state.jobs["new-checker"].outcome.is_none());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "old waiter did not receive its generation's failure"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
}

#[test]
fn pool_lent_enable_on_restart_waits_for_a_saved_freeze_to_be_confirmed() {
    use crate::runner_transport::RunnerReply;
    use wrq_core::{HostConfig, JobId};

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let mut config = HostConfig::parse("[cpus]\ntla=[8,9]\ngeneral=[0]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n[sizes.small]\ncpus=2\nmemory='1GiB'\n").unwrap();
    pool.hosts
        .get_mut("0")
        .unwrap()
        .ledger
        .reload(config.clone());
    let open = |pool| {
        crate::Coordinator::open_pool(
            crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            pool,
            120_000,
        )
        .unwrap()
    };
    let mut coordinator = open(pool.clone());
    let model = crate::coordinator_tests::tla_submission();
    let id = model.id.clone();
    crate::fixtures::submit(&mut coordinator, model, 1).unwrap();
    for name in ["fill", "candidate"] {
        crate::fixtures::submit(
            &mut coordinator,
            crate::fixtures::container_submission(name).unwrap(),
            1,
        )
        .unwrap();
    }
    for _ in 0..2 {
        let placed = coordinator
            .state
            .pool
            .as_mut()
            .unwrap()
            .admit_selected_on(|_, host| host == "0", |_, _| true)
            .unwrap();
        confirm_fake_start(&mut coordinator, &placed, 1, 1);
    }
    assert!(coordinator.state.freeze(&JobId::new(&id), true));
    coordinator.state.jobs.get_mut(&id).unwrap().frozen = true;
    coordinator.save_when_due(true, 2).unwrap();
    drop(coordinator);

    config.lend_tla_as_pool = true;
    pool.hosts.get_mut("0").unwrap().ledger.reload(config);
    let mut coordinator = open(pool);
    coordinator.start_contact_clocks(3);
    crate::pool_service::settle_task(
        &mut coordinator,
        "@0",
        Ok(RunnerReply {
            host: Some("0".into()),
            ..Default::default()
        }),
        4,
    )
    .unwrap();
    let admit = |coordinator: &mut crate::Coordinator<crate::SqliteStore>| {
        coordinator
            .state
            .pool
            .as_mut()
            .unwrap()
            .admit_selected_on(|_, host| host == "0", |_, _| true)
    };
    assert!(coordinator.state.pool.as_ref().unwrap().hosts["0"].available);
    assert!(
        admit(&mut coordinator).is_none(),
        "runner contact is not pause confirmation"
    );
    let mut attempt = ended_attempt();
    attempt.id.clone_from(&id);
    attempt.host = "0".into();
    attempt.phase = wrq_runner::Phase::Running;
    attempt.outcome = None;
    attempt.frozen = true;
    crate::pool_service::settle_task(
        &mut coordinator,
        &id,
        Ok(RunnerReply {
            attempt: Some(attempt),
            ..Default::default()
        }),
        5,
    )
    .unwrap();
    let share = admit(&mut coordinator)
        .unwrap()
        .admission
        .tests_pool
        .unwrap();
    assert!(share.lent);
    assert_eq!(share.ids, [8, 9]);
}

#[test]
fn pool_lent_launch_and_growth_use_the_placed_host_after_restart() {
    pool_lent_recovery(false);
}

#[test]
fn pool_lent_reopen_protects_the_reclaim_target() {
    pool_lent_recovery(true);
}

fn pool_lent_recovery(change_tests_cpus: bool) {
    use crate::runner_transport::{RunnerClient, RunnerReply, RunnerRequest, MOVE_CPUSET};
    use std::sync::{Arc, Mutex};
    use wrq_core::{HostConfig, JobId};

    #[derive(Default)]
    struct Runner(Mutex<Vec<RunnerRequest>>);
    impl RunnerClient for Runner {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            self.0.lock().unwrap().push(request.clone());
            Ok(RunnerReply {
                host: request.expected_host.clone(),
                lent_create_settled: true,
                attempt: (request.verb != MOVE_CPUSET).then(|| {
                    let mut attempt = crate::pool_service_tests::ended_attempt();
                    attempt.id = request.id.clone();
                    attempt.host = "0".into();
                    attempt.phase = wrq_runner::Phase::Running;
                    attempt.outcome = None;
                    attempt
                }),
                ..Default::default()
            })
        }
    }

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let config = HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[8,9,10,11]\ngeneral=[0]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n[sizes.small]\ncpus=2\nmemory='1GiB'\n").unwrap();
    pool.hosts.get_mut("0").unwrap().ledger.reload(config);
    let open_config = |pool| {
        crate::Coordinator::open_pool(
            crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            pool,
            120_000,
        )
    };
    let open = || open_config(pool.clone()).unwrap();
    let mut coordinator = open();
    let model = crate::coordinator_tests::tla_submission();
    let model_id = model.id.clone();
    crate::fixtures::submit(&mut coordinator, model, 1).unwrap();
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("fill").unwrap(),
        1,
    )
    .unwrap();
    for _ in 0..2 {
        let placed = coordinator
            .state
            .pool
            .as_mut()
            .unwrap()
            .admit_selected_on(|_, host| host == "0", |_, _| true)
            .unwrap();
        confirm_fake_start(&mut coordinator, &placed, 1, 1);
    }
    let fake = Arc::new(Runner::default());
    let other = Arc::new(Runner::default());
    let remotes = [
        ("0".into(), fake.clone() as Arc<dyn RunnerClient>),
        ("1".into(), other.clone()),
    ]
    .into();
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("1")
        .unwrap()
        .available = false;
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("lend").unwrap(),
        2,
    )
    .unwrap();
    let mut tasks = crate::pool_service::Tasks::new();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 3).unwrap();
    crate::pool_service::join(tasks.remove("lend").unwrap()).unwrap();
    {
        let calls = fake.0.lock().unwrap();
        let launch = calls.iter().find(|r| r.verb == "runner-start").unwrap();
        let job = launch.job.as_ref().unwrap();
        assert_eq!(job.direct_lent_launch_cpus.as_deref(), Some(&[10, 11][..]));
        assert_eq!(
            launch
                .admission
                .as_ref()
                .unwrap()
                .tests_pool
                .as_ref()
                .unwrap()
                .ids,
            [10, 11]
        );
    }
    drop(coordinator);
    if change_tests_cpus {
        let mut changed = pool.clone();
        let config = HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[8,9,10,11]\ngeneral=[1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n").unwrap();
        changed.hosts.get_mut("0").unwrap().ledger.reload(config);
        let refusal = open_config(changed)
            .err()
            .expect("cannot replace a possible in-flight reclaim target");
        assert!(format!("{refusal:#}").contains("reclaim target"));
        return;
    }
    let mut coordinator = open();
    let id = JobId::new("lend");
    assert!(coordinator.state.pool.as_ref().unwrap().hosts["0"]
        .ledger
        .starts_on_lent_cpus(&id));
    assert!(coordinator.state.pool.as_ref().unwrap().hosts["1"]
        .ledger
        .running()
        .is_empty());
    crate::pool_service::settle_task(&mut coordinator, "lend", Ok(RunnerReply::default()), 4)
        .unwrap();
    assert!(coordinator.state.pool.as_ref().unwrap().hosts["0"]
        .ledger
        .starts_on_lent_cpus(&id));
    let mut recovery = crate::pool_service::recover_admissions(&coordinator, &remotes).unwrap();
    let reply = crate::pool_service::join(recovery.remove("lend").unwrap());
    crate::pool_service::settle_task(&mut coordinator, "lend", reply, 4).unwrap();
    assert!(!coordinator.state.pool.as_ref().unwrap().hosts["0"]
        .ledger
        .starts_on_lent_cpus(&id));
    let ledger = &mut coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger;
    let mut off = ledger.config().clone();
    off.lend_tla_as_pool = false;
    ledger.reload(off);
    assert!(coordinator.state.freeze(&JobId::new(&model_id), true));
    coordinator.state.jobs.get_mut(&model_id).unwrap().frozen = true;
    coordinator.coverage.insert(
        "0".into(),
        wrq_runner::Coverage {
            instance: "runner-a".into(),
            number: 3,
        },
    );
    let mut tasks = crate::pool_service::Tasks::new();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 5).unwrap();
    assert!(
        coordinator.state.jobs["lend"].lent_growth_pending.is_none(),
        "pause is not yet confirmed"
    );
    let pause = crate::pool_service::join(tasks.remove(&model_id).unwrap()).unwrap();
    let mut paused = pause.attempt.unwrap();
    assert!(
        !paused.frozen,
        "fake runner withheld the pause acknowledgment"
    );
    crate::pool_service::settle_task(
        &mut coordinator,
        &model_id,
        Ok(RunnerReply {
            attempt: Some(paused.clone()),
            ..Default::default()
        }),
        5,
    )
    .unwrap();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 5).unwrap();
    assert!(coordinator.state.jobs["lend"].lent_growth_pending.is_none());
    for (key, task) in std::mem::take(&mut tasks) {
        let reply = crate::pool_service::join(task);
        if key != model_id {
            crate::pool_service::settle_task(&mut coordinator, &key, reply, 5).unwrap();
        }
    }
    paused.frozen = true;
    crate::pool_service::settle_task(
        &mut coordinator,
        &model_id,
        Ok(RunnerReply {
            attempt: Some(paused),
            ..Default::default()
        }),
        6,
    )
    .unwrap();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 6).unwrap();
    crate::pool_service::settle_task(
        &mut coordinator,
        "^4:lend",
        Err(anyhow::anyhow!("move reply lost")),
        6,
    )
    .unwrap();
    assert!(coordinator.state.jobs["lend"].lent_growth_pending.is_some());
    crate::pool_service::settle_task(
        &mut coordinator,
        "^2:lend",
        Ok(RunnerReply {
            host: Some("0".into()),
            ..Default::default()
        }),
        6,
    )
    .unwrap();
    assert!(coordinator.state.jobs["lend"].lent_move.is_none());
    for (key, task) in tasks {
        let reply = crate::pool_service::join(task);
        crate::pool_service::settle_task(&mut coordinator, &key, reply, 7).unwrap();
    }
    assert_eq!(
        coordinator.state.jobs["lend"]
            .lent_move
            .as_ref()
            .unwrap()
            .cpu_ids,
        [8, 9, 10, 11]
    );
    assert!(other.0.lock().unwrap().is_empty());
}

#[test]
fn docker_pool_tick_commits_tla_host_and_resources_before_contacting_runner() {
    use crate::Store;
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64", "linux/arm64"]),
        120_000,
    )
    .unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::coordinator_tests::tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 0).unwrap();
    let missing = crate::runner_transport::Remote {
        context: "default".into(),
        container: format!(
            "wrq-missing-placement-{}",
            root.path().file_name().unwrap().to_string_lossy()
        ),
    };
    let remotes =
        std::collections::BTreeMap::from([("0".into(), std::sync::Arc::new(missing) as _)]);
    coordinator.model_runners.insert("0".into(), (None, false));
    let mut tasks = std::collections::BTreeMap::new();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 1).unwrap();
    let saved = coordinator.store.load().unwrap().unwrap();
    assert_eq!(saved.jobs[&id].host.as_deref(), Some("0"));
    assert_eq!(saved.jobs[&id].phase, wrq_runner::Phase::Running);
    assert_eq!(saved.jobs[&id].cpu_ids, [0]);
    assert_eq!(
        saved.pool.as_ref().unwrap().hosts["0"].ledger.running()[0].memory_mib,
        1024
    );
    // The job keeps what it was admitted with, saved with the admission.
    assert_eq!(
        saved.jobs[&id].admitted,
        Some(crate::Admitted {
            cpu_rounded_from: None,
            cpu_rounding: None,
            cpus: 1,
            pool_size: None,
            pool_lent: false,
            memory_mib: 1024,
            cap_secs: Some(300),
            disk_cap_mib: None
        })
    );
    let result = tasks.remove(&id).unwrap().join().unwrap();
    assert!(result.unwrap_err().to_string().contains("runner transport"));
    assert_eq!(
        coordinator.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .running()
            .len(),
        1,
        "transport failure cannot release a committed reservation"
    );
}

#[test]
fn pool_volume_identity_distinguishes_sources_and_keys() {
    let source = crate::Source {
        project: "a/b".into(),
        worktree: "c".into(),
        agent: None,
        branch: None,
        repository: None,
        owner: None,
    };
    let other = crate::Source {
        project: "a".into(),
        worktree: "b/c".into(),
        agent: None,
        branch: None,
        repository: None,
        owner: None,
    };
    assert_ne!(
        crate::pool_config::volume_id(&source, "cache"),
        crate::pool_config::volume_id(&other, "cache")
    );
}

#[test]
fn pool_keeps_reservations_until_runner_cleanup_finishes() {
    for outcome in [
        wrq_runner::Outcome::Passed,
        wrq_runner::Outcome::Paused("at cap".into()),
    ] {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = crate::Coordinator::open_pool(
            crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            crate::pool_config_tests::pool(&["linux/amd64"]),
            120_000,
        )
        .unwrap();
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::coordinator_tests::submission());
        coordinator.handle(&request, 0).unwrap();
        coordinator
            .state
            .pool
            .as_mut()
            .unwrap()
            .admit_next(|_| true)
            .unwrap();
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.host = Some("0".into());
        job.phase = wrq_runner::Phase::Running;
        let mut attempt = crate::pool_service_tests::ended_attempt();
        attempt.outcome = Some(outcome.clone());
        coordinator
            .observed("job-1", Ok(attempt.clone()), false)
            .unwrap();
        assert_eq!(
            coordinator.state.pool.as_ref().unwrap().hosts["0"]
                .ledger
                .running()
                .len(),
            1
        );
        assert_eq!(
            coordinator.state.jobs["job-1"].phase,
            wrq_runner::Phase::Running
        );
        attempt.cleaned = true;
        attempt.written_bytes = Some(123);
        let reply = crate::runner_transport::RunnerReply {
            attempt: Some(attempt),
            ..Default::default()
        };
        let wire = serde_json::to_vec(&reply).unwrap();
        let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&wire).unwrap();
        coordinator
            .observed("job-1", Ok(reply.attempt.unwrap()), false)
            .unwrap();
        assert_eq!(coordinator.state.jobs["job-1"].written_bytes, Some(123));
        assert_eq!(
            coordinator.state.pool.as_ref().unwrap().hosts["0"]
                .ledger
                .running(),
            []
        );
        assert_eq!(coordinator.state.jobs["job-1"].outcome, Some(outcome));
    }
}

/// A runner that records the coverage of each snapshot it receives and answers with one of its own.
struct Retaining(std::sync::Mutex<Vec<Option<wrq_runner::Coverage>>>);

impl crate::runner_transport::RunnerClient for Retaining {
    fn call(
        &self,
        request: &crate::runner_transport::RunnerRequest,
    ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
        if request.verb == "runner-retain" {
            self.0
                .lock()
                .map_err(|_poison| anyhow::anyhow!("coverage lock poisoned"))?
                .push(request.coverage.clone());
        }
        Ok(crate::runner_transport::RunnerReply::default())
    }
}

#[test]
fn a_snapshot_carries_the_last_retain_reply_of_its_host_and_none_before_it() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let runner = std::sync::Arc::new(Retaining(std::sync::Mutex::default()));
    let remotes: crate::runner_transport::Runners = [("0".to_owned(), runner.clone() as _)].into();
    let snapshot = |coordinator: &mut crate::Coordinator<_>| {
        let mut tasks = crate::pool_service::Tasks::new();
        crate::pool_service::refresh(coordinator, &remotes, &mut tasks).unwrap();
        tasks.remove("$0").unwrap().join().unwrap().unwrap()
    };
    snapshot(&mut coordinator);
    let coverage = wrq_runner::Coverage {
        instance: "0123456789abcdef".into(),
        number: 7,
    };
    let reply = crate::runner_transport::RunnerReply {
        coverage: Some(coverage.clone()),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "$0", Ok(reply), 1).unwrap();
    snapshot(&mut coordinator);
    // A reply from a runner that names none (an older one) withdraws the coverage again.
    let silent = crate::runner_transport::RunnerReply::default();
    crate::pool_service::settle_task(&mut coordinator, "$0", Ok(silent), 2).unwrap();
    snapshot(&mut coordinator);
    assert_eq!(*runner.0.lock().unwrap(), [None, Some(coverage), None]);
}

struct ReclaimRunner {
    host: &'static str,
    calls: std::sync::atomic::AtomicUsize,
    confirm: std::sync::atomic::AtomicBool,
    unfreezes: std::sync::atomic::AtomicUsize,
    confirmed: std::sync::atomic::AtomicBool,
}

impl crate::runner_transport::RunnerClient for ReclaimRunner {
    fn call(
        &self,
        request: &crate::runner_transport::RunnerRequest,
    ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
        use std::sync::atomic::Ordering::SeqCst;
        if request.verb == "runner-unfreeze" {
            assert!(self.confirmed.load(SeqCst));
            self.unfreezes.fetch_add(1, SeqCst);
            anyhow::bail!("fake unfreeze observation omitted");
        }
        if request.verb != crate::runner_transport::MOVE_CPUSET {
            anyhow::bail!("no observation from fake");
        }
        assert_eq!(request.expected_host.as_deref(), Some(self.host));
        assert_eq!(request.id, format!("borrower-{}", self.host));
        let placement = request.placement_move.as_ref().unwrap();
        assert_eq!(placement.instance, format!("runner-{}", self.host));
        assert_eq!(placement.cpus, [0]);
        self.calls.fetch_add(1, SeqCst);
        anyhow::ensure!(self.confirm.load(SeqCst), "lost reclaim reply");
        self.confirmed.store(true, SeqCst);
        Ok(crate::runner_transport::RunnerReply {
            host: Some(self.host.into()),
            ..Default::default()
        })
    }
}

#[test]
fn pool_reclaim_waits_for_the_selected_hosts_reply() {
    pool_reclaim_waits(false, false);
}

#[test]
fn pool_reclaim_before_thaw_waits_for_the_owning_hosts_reply() {
    pool_reclaim_waits(true, false);
}

#[test]
fn pool_reclaim_does_not_pin_fresh_model_after_host_loss() {
    pool_reclaim_waits(false, true);
}

fn pool_reclaim_waits(thaw: bool, failover: bool) {
    use std::{
        sync::{atomic::Ordering::SeqCst, Arc},
        time::{Duration, Instant},
    };
    use wrq_core::{HostConfig, JobId};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let config = HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[8,9,10,11]\ngeneral=[0]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n[sizes.small]\ncpus=2\nmemory='1GiB'\n").unwrap();
    for host in pool.hosts.values_mut() {
        host.ledger.reload(config.clone());
    }
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    let model = crate::coordinator_tests::tla_submission();
    let id = model.id.clone();
    let model_id = JobId::new(&id);
    if thaw {
        crate::fixtures::submit(&mut coordinator, model.clone(), 1).unwrap();
        let placed = coordinator
            .state
            .pool
            .as_mut()
            .unwrap()
            .admit_next(|_| true)
            .unwrap();
        confirm_fake_start(&mut coordinator, &placed, 1, 1);
        coordinator.state.freeze(&model_id, true);
        coordinator
            .state
            .pool
            .as_mut()
            .unwrap()
            .hosts
            .get_mut("0")
            .unwrap()
            .ledger
            .observe_manual_freeze(&model_id, true);
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.frozen = true;
        job.attempt.as_mut().unwrap().frozen = true;
    }
    let mut remotes = crate::runner_transport::Runners::new();
    let mut fakes = Vec::new();
    for host in ["0", "1"] {
        for id in [format!("fill-{host}"), format!("borrower-{host}")] {
            crate::fixtures::submit(
                &mut coordinator,
                crate::fixtures::container_submission(&id).unwrap(),
                1,
            )
            .unwrap();
            let pool = coordinator.state.pool.as_mut().unwrap();
            let placed = pool
                .admit_selected_on(|_, h| h == host, |_, _| true)
                .unwrap();
            assert_eq!(
                placed.admission.tests_pool.as_ref().unwrap().lent,
                id.starts_with("borrower-")
            );
            coordinator
                .state
                .jobs
                .get_mut(&id)
                .unwrap()
                .record_admission(&placed.admission, None, None);
            confirm_fake_start(&mut coordinator, &placed, 1, 1);
        }
        coordinator.coverage.insert(
            host.into(),
            wrq_runner::Coverage {
                instance: format!("runner-{host}"),
                number: 2,
            },
        );
        coordinator.model_runners.insert(host.into(), (None, false));
        let fake = Arc::new(ReclaimRunner {
            host,
            calls: Default::default(),
            confirm: Default::default(),
            unfreezes: Default::default(),
            confirmed: Default::default(),
        });
        remotes.insert(host.into(), fake.clone());
        fakes.push(fake);
    }
    if thaw {
        assert!(coordinator.state.freeze(&model_id, false));
    } else {
        crate::fixtures::submit(&mut coordinator, model, 2).unwrap();
    }
    let mut tasks = crate::pool_service::Tasks::new();
    if !thaw && !failover {
        let borrower = coordinator
            .state
            .jobs
            .get_mut("borrower-0")
            .unwrap()
            .attempt
            .take();
        crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 3).unwrap();
        let ledger = &coordinator.state.pool.as_ref().unwrap().hosts["0"].ledger;
        assert!(ledger.starts_on_lent_cpus(&JobId::new("borrower-0")));
        assert_eq!(fakes[0].calls.load(SeqCst), 0);
        coordinator
            .state
            .jobs
            .get_mut("borrower-0")
            .unwrap()
            .attempt = borrower;
    }
    let failed_before = coordinator.state.pool.as_ref().unwrap().hosts["0"]
        .ledger
        .failed_reclaims();
    let start = Instant::now();
    let mut tick_until = |coordinator: &mut crate::Coordinator<_>,
                          now,
                          age,
                          ready: &dyn Fn(&crate::Coordinator<_>) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let pool = coordinator.state.pool.as_mut().unwrap();
            for host in ["0", "1"] {
                if pool.hosts[host].available {
                    pool.contact(host, wrq_core::HostEvent::Answered, now);
                }
            }
            crate::pool_service::tick_at(
                coordinator,
                &remotes,
                &mut tasks,
                now,
                start + Duration::from_secs(age),
            )
            .unwrap();
            if ready(coordinator) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected selected-host reclaim to progress"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
        }
    };
    tick_until(&mut coordinator, 3, 0, &|c| {
        c.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .failed_reclaims()
            > failed_before
    });
    let job = &coordinator.state.jobs[&id];
    if thaw {
        assert!(job.frozen);
    } else {
        assert_eq!(job.phase, wrq_runner::Phase::Queued);
    }
    let progress = coordinator
        .progress_of(job, std::slice::from_ref(&model_id))
        .unwrap();
    let note = progress.waiting_for.as_deref().unwrap();
    assert!(progress.line(job, 3).contains(note));
    assert!(progress.describe().unwrap().contains(note));
    assert!(!note.contains("deadline"));
    assert!(
        note.contains("host 0") && note.contains("8,9") && note.contains("lost reclaim reply"),
        "{note}"
    );
    if thaw {
        assert!(coordinator.state.freeze(&model_id, true));
        assert!(coordinator
            .progress_of(&coordinator.state.jobs[&id], &[])
            .unwrap()
            .waiting_for
            .is_none());
        assert!(coordinator.state.freeze(&model_id, false));
    }
    // A wall-clock jump past the deadline does not age the reclaim clock.
    tick_until(&mut coordinator, 120_003, 0, &|c| {
        let progress = c
            .progress_of(&c.state.jobs[&id], std::slice::from_ref(&model_id))
            .unwrap();
        assert!(!progress
            .waiting_for
            .as_deref()
            .unwrap()
            .contains("deadline"));
        true
    });
    tick_until(&mut coordinator, 120_004, 60, &|c| {
        let job = &c.state.jobs[&id];
        assert!(if thaw {
            job.frozen
        } else {
            job.phase == wrq_runner::Phase::Queued
        });
        assert_eq!(
            c.state.pool.as_ref().unwrap().hosts["0"].ledger.reclaims(),
            0
        );
        c.progress_of(job, std::slice::from_ref(&model_id))
            .unwrap()
            .waiting_for
            .is_some_and(|note| note.contains("reclaim deadline") && note.contains("borrower-0"))
    });
    if failover {
        let pool = coordinator.state.pool.as_mut().unwrap();
        assert!(pool.pinned_host(&model_id).is_none());
        pool.hosts.get_mut("0").unwrap().available = false;
        pool.hosts
            .get_mut("1")
            .unwrap()
            .ledger
            .finish(&JobId::new("borrower-1"));
    } else {
        fakes[0].confirm.store(true, SeqCst);
    }
    tick_until(&mut coordinator, 120_005, 61, &|c| {
        let job = &c.state.jobs[&id];
        job.phase == wrq_runner::Phase::Running
            && !job.frozen
            && (!thaw || fakes[0].unfreezes.load(SeqCst) > 0)
    });
    if failover {
        assert_eq!(coordinator.state.jobs[&id].host.as_deref(), Some("1"));
        assert_eq!(fakes[1].calls.load(SeqCst), 0);
        return;
    }
    assert_eq!(coordinator.state.jobs[&id].host.as_deref(), Some("0"));
    let ledger = &coordinator.state.pool.as_ref().unwrap().hosts["0"].ledger;
    assert_eq!(
        ledger
            .running()
            .iter()
            .find(|a| a.id == model_id)
            .unwrap()
            .cpus,
        [8, 9]
    );
    assert!(fakes[0].calls.load(SeqCst) >= 2);
    assert_eq!(fakes[1].calls.load(SeqCst), 0);
    assert!(
        coordinator.state.pool.as_ref().unwrap().hosts["1"]
            .ledger
            .running()[1]
            .tests_pool
            .as_ref()
            .unwrap()
            .lent
    );
}

struct LoadRunner {
    host: &'static str,
    load: [f64; 2],
}

impl crate::runner_transport::RunnerClient for LoadRunner {
    fn call(
        &self,
        request: &crate::runner_transport::RunnerRequest,
    ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
        anyhow::ensure!(
            request.verb == "runner-cpu-load",
            "unexpected request {}",
            request.verb
        );
        Ok(crate::runner_transport::RunnerReply {
            host: Some(self.host.into()),
            cpu_loads: (0..4).map(|cpu| (cpu, self.load)).collect(),
            ..Default::default()
        })
    }
}

fn read_fake_loads(
    coordinator: &mut crate::Coordinator<crate::SqliteStore>,
    loads: [[f64; 2]; 2],
    now: u64,
) {
    let remotes = ["0", "1"]
        .into_iter()
        .zip(loads)
        .map(|(host, load)| {
            (
                host.to_owned(),
                std::sync::Arc::new(LoadRunner { host, load }) as _,
            )
        })
        .collect();
    let mut tasks = crate::pool_service::Tasks::new();
    crate::pool_service::refresh_cpu_load(coordinator, &remotes, &mut tasks, &mut 0, now);
    assert_eq!(tasks.len(), 2);
    for (id, task) in tasks {
        crate::pool_service::settle_task(coordinator, &id, task.join().unwrap(), now).unwrap();
    }
}

fn load_aware_pool(root: &std::path::Path) -> crate::Coordinator<crate::SqliteStore> {
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1,2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true\n").unwrap();
    for host in pool.hosts.values_mut() {
        host.ledger.reload(config.clone());
    }
    crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        pool,
        120_000,
    )
    .unwrap()
}

#[test]
fn a_loaded_host_takes_nothing_while_an_idle_host_admits() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = load_aware_pool(root.path());
    for host in coordinator.state.pool.as_mut().unwrap().hosts.values_mut() {
        let mut config = host.ledger.config().clone();
        config.admit_by_load.hold_pressure_pct = 20;
        config.admit_by_load.resume_pressure_pct = 5;
        host.ledger.reload(config);
    }
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-1").unwrap(),
        1000,
    )
    .unwrap();
    // Both hosts have actual room, but their brakes prevent an otherwise fitting start.
    read_fake_loads(&mut coordinator, [[30.0, 10.0], [35.0, 10.0]], 1000);
    assert!(place_with_load(&mut coordinator, 1000).is_none());
    let holds = |coordinator: &crate::Coordinator<_>, host: &str| {
        coordinator.state.pool.as_ref().unwrap().hosts[host]
            .ledger
            .brake_totals()
            .1
    };
    assert_eq!(holds(&coordinator, "0"), 1);
    assert_eq!(holds(&coordinator, "1"), 1);
    assert!(place_with_load(&mut coordinator, 1000).is_none());
    assert_eq!(holds(&coordinator, "0"), 1);
    read_fake_loads(&mut coordinator, [[16.0, 10.0], [0.0, 0.0]], 2000);
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-2").unwrap(),
        2000,
    )
    .unwrap();
    assert_eq!(place_with_load(&mut coordinator, 2000).unwrap().host, "1");
    assert_eq!(holds(&coordinator, "0"), 2);
    assert_eq!(
        coordinator.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .running(),
        []
    );
}

fn place_with_load(
    coordinator: &mut crate::Coordinator<crate::SqliteStore>,
    now: u64,
) -> Option<wrq_core::PoolAdmission> {
    crate::admission_cpu::refresh_pool(coordinator, now);
    coordinator.state.pool.as_mut()?.admit_next(|_| true)
}

fn confirm_fake_start(
    coordinator: &mut crate::Coordinator<crate::SqliteStore>,
    placed: &wrq_core::PoolAdmission,
    runner_start: u64,
    now: u64,
) {
    let id = placed.admission.id.to_string();
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.host = Some(placed.host.clone());
    job.phase = wrq_runner::Phase::Running;
    let mut attempt = ended_attempt();
    attempt.id.clone_from(&id);
    attempt.host.clone_from(&placed.host);
    attempt.phase = wrq_runner::Phase::Running;
    attempt.started_ms = runner_start;
    attempt.outcome = None;
    let reply = crate::runner_transport::RunnerReply {
        attempt: Some(attempt),
        ..Default::default()
    };
    crate::pool_service::settle_task(coordinator, &id, Ok(reply), now).unwrap();
}

#[test]
fn remote_pool_load_refreshes_while_inventory_is_delayed() {
    use crate::runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners};
    use std::sync::{mpsc, Arc, Mutex};

    struct DelayedInventory(Mutex<mpsc::Receiver<()>>);
    impl RunnerClient for DelayedInventory {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            match request.verb.as_str() {
                "runner-info" => {
                    self.0
                        .lock()
                        .unwrap()
                        .recv_timeout(std::time::Duration::from_secs(5))?;
                    anyhow::bail!("inventory failed");
                }
                "runner-cpu-load" => Ok(RunnerReply {
                    host: Some("0".into()),
                    cpu_loads: [(0, [20.0, 40.0])].into(),
                    ..Default::default()
                }),
                "runner-retain" => Ok(RunnerReply::default()),
                verb => panic!("unexpected request {verb}"),
            }
        }
    }
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    pool.hosts.get_mut("0").unwrap().ledger.reload(config);
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    let (release, wait) = mpsc::channel();
    let runner: Arc<dyn RunnerClient> = Arc::new(DelayedInventory(Mutex::new(wait)));
    let remotes = Runners::from([("0".into(), runner)]);
    let mut tasks = crate::pool_service::Tasks::new();
    crate::pool_service::refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    let started = crate::service::now();
    let mut last_load_poll = 0;
    let capture = |coordinator: &crate::Coordinator<crate::SqliteStore>, at| {
        crate::allocation_snapshot::capture(&coordinator.state, "0", at)[0]
            .host
            .pool_loads
            .as_ref()
            .and_then(|load| load.tests)
    };
    let want = Some(wrq_core::PoolLoad {
        avg10: 20.0,
        avg60: 40.0,
        max_cpu_avg10: 20.0,
    });
    for at in [started, started + 4_000] {
        crate::pool_service::refresh_cpu_load(
            &coordinator,
            &remotes,
            &mut tasks,
            &mut last_load_poll,
            at,
        );
        let sample = tasks
            .remove("%load:0")
            .expect("remote CPU load has a dedicated refresh")
            .join()
            .unwrap();
        crate::pool_service::settle_task(&mut coordinator, "%load:0", sample, at).unwrap();
        assert!(!tasks["@0"].is_finished());
    }
    let across_gap = started + 5_500;
    assert_eq!(capture(&coordinator, across_gap), want);
    release.send(()).unwrap();
    let inventory = tasks.remove("@0").unwrap().join().unwrap();
    assert_eq!(
        inventory.as_ref().unwrap_err().to_string(),
        "inventory failed"
    );
    crate::pool_service::settle_task(&mut coordinator, "@0", inventory, across_gap).unwrap();
    assert_eq!(capture(&coordinator, across_gap), want);
    crate::pool_service::settle_task(
        &mut coordinator,
        "%load:0",
        Err(anyhow::anyhow!("load poll timed out")),
        across_gap,
    )
    .unwrap();
    assert_eq!(capture(&coordinator, across_gap), want);
    assert_eq!(capture(&coordinator, started + 10_000), None);
    tasks.remove("$0").unwrap().join().unwrap().unwrap();
}

#[test]
fn pool_device_writes_follow_the_named_runner_info() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let ledger = &mut coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger;
    let mut config = ledger.config().clone();
    config.disk.device = Some("nvme0n1".into());
    ledger.reload(config);
    let now = crate::service::now();
    let reading = wrq_core::DiskWriteReading {
        device: "nvme0n1".into(),
        sampled_at_ms: Some(now),
        written_today_bytes: Some(6_000_000_000_001),
        written_24h_bytes: Some(50),
        window_secs: Some(86_400),
        approximate: Some(true),
    };
    let reply = crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        disk_writes: Some(reading.clone()),
        ..Default::default()
    };
    let wire = serde_json::to_vec(&reply).unwrap();
    let reply = serde_json::from_slice(&wire).unwrap();
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), now).unwrap();
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "0");
    assert_eq!(host["disk_writes"]["level"], "warn");
    assert_eq!(
        host["disk_writes"]["written_today_bytes"],
        6_000_000_000_001_u64
    );
    assert_eq!(host["disk_writes"]["window_secs"], 86_400);
    crate::pool_service::settle_task(
        &mut coordinator,
        "@0",
        Err(anyhow::anyhow!("runner offline")),
        now,
    )
    .unwrap();
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "0");
    assert!(host["disk_writes"]["written_today_bytes"].is_null());
    assert!(host["disk_writes"].get("level").is_none());
    let reply = crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        disk_writes: Some(reading.clone()),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), now).unwrap();
    let reply = crate::runner_transport::RunnerReply {
        host: Some("other".into()),
        disk_writes: Some(reading),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), now).unwrap();
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "0");
    assert!(host["disk_writes"]["written_today_bytes"].is_null());
    assert!(host["disk_writes"].get("level").is_none());
}

#[test]
fn state_volume_is_per_host_and_an_old_runner_clears_it() {
    use serde_json::json;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]),
        120_000,
    )
    .unwrap();
    let old = crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        ..Default::default()
    };
    let mut wire = serde_json::to_value(old).unwrap();
    assert!(wire.get("state_volume").is_none());
    let sizes = json!({"database_bytes":11,"backups_bytes":12,"attempts_bytes":13,"archives_bytes":14,"samples_bytes":15,"partial":false});
    wire["state_volume"] = sizes.clone();
    let reply = serde_json::from_value(wire.clone()).unwrap();
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), 1).unwrap();
    let view =
        |c: &crate::Coordinator<_>, name| crate::http_views::host(&c.state.host_view_input(), name);
    assert_eq!(view(&coordinator, "0")["state_volume"], sizes);
    assert!(view(&coordinator, "1").get("state_volume").is_none());
    wire.as_object_mut().unwrap().remove("state_volume");
    let reply = serde_json::from_value(wire).unwrap();
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), 2).unwrap();
    assert!(view(&coordinator, "0").get("state_volume").is_none());
}

fn fake_disk(free_gib: u64) -> wrq_core::DiskSpace {
    wrq_core::DiskSpace {
        filesystem: "fake".into(),
        free_bytes: free_gib << 30,
        total_bytes: 100 << 30,
    }
}

#[test]
fn a_runner_reporting_a_short_disk_stops_placement_on_its_host_until_it_reports_room() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let report = |free_gib| crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        disk: vec![fake_disk(free_gib)],
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(report(5)), 1).unwrap();
    let pool = coordinator.state.pool.as_mut().unwrap();
    pool.submit(wrq_core::PoolJob {
        source: None,
        name: None,
        request: wrq_core::JobRequest {
            id: wrq_core::JobId::new("waits"),
            kind: wrq_core::JobKind::Container,
            priority: None,
            cpus: Some(1),
            memory_mib: Some(128),
            size: None,
        },
        platforms: None,
        volumes: std::collections::BTreeSet::new(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    })
    .unwrap();
    assert!(pool.admit_next(|_| true).is_none());
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "0");
    assert_eq!(host["disk"][0]["free_bytes"], 5u64 << 30);
    assert_eq!(host["disk"][0]["floor_bytes"], 50u64 << 30);
    assert_eq!(host["disk"][0]["short"], true);
    assert_eq!(host["waiting"][0]["waiting_for"], "disk space");
    assert_eq!(
        coordinator
            .state
            .waiting_for(&wrq_core::JobId::new("waits")),
        Some("disk space on 0".into())
    );
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(report(60)), 2).unwrap();
    let pool = coordinator.state.pool.as_mut().unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "0");
}

#[test]
fn a_held_queue_is_one_reason_whatever_the_number_of_hosts() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]),
        120_000,
    )
    .unwrap();
    let waits = wrq_core::JobId::new("waits");
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .submit(wrq_core::PoolJob {
            source: None,
            name: None,
            request: wrq_core::JobRequest {
                id: waits.clone(),
                kind: wrq_core::JobKind::Container,
                priority: None,
                cpus: Some(1),
                memory_mib: Some(128),
                size: None,
            },
            platforms: None,
            volumes: std::collections::BTreeSet::new(),
            pinned: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            requires_privileged: false,
            ci: false,
        })
        .unwrap();
    coordinator
        .handle(&crate::Request::new("queue-hold"), 1)
        .unwrap();
    assert_eq!(
        coordinator.state.waiting_for(&waits),
        Some("queue held".into())
    );
    for host in ["0", "1"] {
        let record = crate::http_views::host(&coordinator.state.host_view_input(), host);
        assert_eq!(record["waiting"][0]["waiting_for"], "queue held");
    }
}

#[test]
fn runner_info_volume_error_preserves_volumes_and_updates_telemetry() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let now = crate::service::now();
    let initial = crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        volumes: std::collections::BTreeSet::from(["cargo-registry".into()]),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(initial), now).unwrap();
    let reading = wrq_core::DiskWriteReading {
        device: "nvme1n1".into(),
        sampled_at_ms: Some(now),
        written_today_bytes: Some(1234),
        written_24h_bytes: Some(5678),
        window_secs: Some(86_400),
        approximate: Some(false),
    };
    let pressure = wrq_core::CpuPressure {
        avg10: 12.5,
        avg60: 8.0,
        load1_per_cpu: 1.5,
    };
    let degraded = crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        volumes_error: Some("/volumes timed out".into()),
        disk_writes: Some(reading),
        cpu_pressure: Some(pressure),
        state_volume: Some(wrq_core::StateVolumeSize {
            attempts_bytes: 42,
            ..Default::default()
        }),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(degraded), now).unwrap();
    let host = coordinator
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .get("0")
        .unwrap();
    assert!(host.volumes.contains("cargo-registry"));
    assert_eq!(host.ledger.cpu_pressure, Some(pressure));
    assert_eq!(
        host.ledger.state_volume.as_ref().map(|s| s.attempts_bytes),
        Some(42)
    );
    assert_eq!(
        host.ledger
            .disk_writes(now)
            .and_then(|d| d.written_today_bytes),
        Some(1234)
    );
}

#[test]
fn bind_expected_host_sets_host_for_lent_pool_admission() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("j1").unwrap(),
        1_000,
    )
    .unwrap();
    let mut job = coordinator.state.jobs.get("j1").unwrap().clone();
    job.host = Some("pve2".into());
    let mut lent_req = crate::runner_transport::RunnerRequest::new("runner-start", "a1");
    lent_req.admission = Some(wrq_core::Admission {
        id: wrq_core::JobId::new("j1"),
        cpus: vec![4, 5],
        memory_mib: 1024,
        borrowed: vec![4, 5],
        tests_pool: Some(wrq_core::TestsShare {
            ids: vec![4, 5],
            cpus: 2,
            lent: true,
        }),
        cpu_rounded_from: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
    });
    crate::pool_service::bind_expected_host(&mut lent_req, &job);
    assert_eq!(lent_req.expected_host.as_deref(), Some("pve2"));

    let mut normal_req = crate::runner_transport::RunnerRequest::new("runner-start", "a2");
    normal_req.admission = Some(wrq_core::Admission {
        id: wrq_core::JobId::new("j2"),
        cpus: vec![16, 17],
        memory_mib: 1024,
        borrowed: vec![],
        tests_pool: Some(wrq_core::TestsShare {
            ids: vec![16, 17],
            cpus: 2,
            lent: false,
        }),
        cpu_rounded_from: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
    });
    crate::pool_service::bind_expected_host(&mut normal_req, &job);
    assert_eq!(normal_req.expected_host, None);
}
