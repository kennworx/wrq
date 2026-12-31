pub(crate) fn ended_attempt() -> wrq_runner::Attempt {
    serde_json::from_value(serde_json::json!({
        "id":"job-1","host":"0","project_name":"fixture","tree":".","compose":"compose.yml","service":"job",
        "source_project":"test","source_worktree":"/a","cpu_ids":[0],"memory_limit":134_217_728,
        "phase":"Ended","outcome":"Passed","started_at":"1970-01-01T00:00:01.000Z","ended_at":"1970-01-01T00:00:02.000Z","timeout":"5s","boot_id":"test",
        "outputs":[],"stop_reason":null,"cleaned":false,
        "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
        "last_output_at":null,"steps":[],"diagnostics":[],"log":[],"omitted":0,"seen":{}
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
        Manager, SqliteStore,
    };
    use wrq_core::JobId;
    use wrq_runner::Phase;

    const DEADLINE: u64 = 130_000;
    const OWNER: &str = "original-runner";
    const ID: &str = "job-1";

    fn grant(root: &std::path::Path, capable: bool) -> Manager<SqliteStore> {
        let mut coordinator = with_runner(root, capable);
        admit(&mut coordinator);
        coordinator
    }

    fn with_runner(root: &std::path::Path, capable: bool) -> Manager<SqliteStore> {
        let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
        let ledger = &mut pool.hosts.get_mut("0").unwrap().ledger;
        let mut config = ledger.config().clone();
        config.admit_by_load.start_confirm_secs = 120;
        ledger.reload(config);
        let mut coordinator = Manager::open_pool(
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

    fn admit(coordinator: &mut Manager<SqliteStore>) {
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
        coordinator: &mut Manager<SqliteStore>,
        result: anyhow::Result<RunnerReply>,
    ) -> Vec<String> {
        let remote: Arc<dyn RunnerClient> = Arc::new(Close(Mutex::new(Some(result))));
        let remotes = Runners::from([("0".into(), remote)]);
        request_start_proofs(
            coordinator,
            &remotes,
            wrq_core::UnixMillis::from_millis(DEADLINE - 1),
        );
        assert!(coordinator.start_proofs.is_empty());
        request_start_proofs(
            coordinator,
            &remotes,
            wrq_core::UnixMillis::from_millis(DEADLINE),
        );
        let task = &coordinator.start_proofs[ID].1;
        let start = Instant::now();
        while !task.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(2));
            std::thread::yield_now();
        }
        coordinator.collect_start_proofs(DEADLINE + 1).unwrap()
    }

    // r[verify jobs.stale-report]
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

    // r[verify jobs.stale-report]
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
        request_start_proofs(
            &mut coordinator,
            &Runners::new(),
            wrq_core::UnixMillis::from_millis(DEADLINE + 4_000),
        );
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
            wrq_core::UnixMillis::from_millis(DEADLINE),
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
        request_start_proofs(
            &mut coordinator,
            &Runners::new(),
            wrq_core::UnixMillis::from_millis(DEADLINE),
        );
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
        assert_eq!(start.start_confirm_window_secs, Some(119));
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
        assert_eq!(request.start_confirm_window_secs, Some(118));
        assert_eq!(request.start_confirm_deadline_ms, Some(DEADLINE));
        assert_eq!(request.start_confirmation_instance.as_deref(), Some(OWNER));
    }
}
