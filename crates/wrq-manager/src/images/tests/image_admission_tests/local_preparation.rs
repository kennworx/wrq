#[test]
fn queued_job_rebuilds_a_missing_claimed_image() {
    missing_image_at_start(true, false, 0, Some(&Outcome::Passed));
}

#[test]
fn queued_job_rebuilds_a_missing_image_without_a_claim_token() {
    missing_image_at_start(false, false, 0, Some(&Outcome::Passed));
}

#[test]
fn cancelling_a_start_with_a_missing_claimed_image_does_not_rebuild() {
    missing_image_at_start(true, false, 3, Some(&Outcome::Cancelled));
}

#[test]
fn drain_saves_the_queue_after_a_stale_prepared_start() {
    missing_image_at_start(true, false, 0, None);
}

#[test]
fn drain_requeues_a_missing_declared_base_without_saving_an_attempt() {
    missing_image_at_start(false, true, 0, None);
}

#[test]
fn queued_job_rebuilds_a_missing_declared_base() {
    missing_image_at_start(false, true, 0, Some(&Outcome::Passed));
}

#[test]
fn local_stale_prepared_start_bounds_retries() {
    missing_image_at_start(
        true,
        false,
        3,
        Some(&Outcome::Error(
            "prepared image claim is stale after 3 re-preparations".into(),
        )),
    );
}

fn missing_image_at_start(claimed: bool, base: bool, retries: u8, expected: Option<&Outcome>) {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut coordinator = crate::Manager::open(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.clone(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let config = wrq_runner::RunnerConfig {
        orphan_grace: Duration::ZERO,
        ..wrq_runner::RunnerConfig::default()
    };
    let runner = Arc::new(wrq_runner::Runner::open(root.join("attempts"), config).unwrap());
    let id = "queued-build";
    let mut submission = crate::fixtures::container_submission(id).unwrap();
    submission.archive = crate::archive_tests::archive_files(&[
        (
            "compose.yml",
            "services: {job: {build: ., command: [sh, -c, 'exit 0']}}",
        ),
        ("Dockerfile", "FROM alpine:3.20\n"),
    ]);
    submission.lease = None;
    submission.job_file = submission
        .job_file
        .replace("cpus=1", "cpus=2")
        .replace("memory='128MiB'", "memory='1GiB'");
    if base {
        declare_fixture_base(&mut submission);
    }
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    let reply = coordinator.handle(&request, crate::service::now()).unwrap();
    assert!(reply.error.is_none(), "{:?}", reply.error);
    let job = coordinator.state.jobs.get(id).unwrap();
    let file = JobFile::parse_saved(&job.job_file).unwrap();
    let (mut images, inputs) = runner
        .resolve_images(&job.tree, file.job(&job.name).unwrap(), id)
        .unwrap();
    let tag = inputs["job"].image(runner.instance());
    let component = if base { "job-base-image" } else { "job" };
    fake.image_with_labels(
        &tag,
        &job.tree,
        [
            ("wrq.managed".into(), "true".into()),
            ("wrq.component".into(), component.into()),
            ("wrq.image.runner".into(), runner.instance().into()),
        ]
        .into(),
    );
    if base {
        let (check, _, _) =
            super::check(&runner, job, &job.id, &Default::default(), &mut Vec::new()).unwrap();
        let super::Check::Ready(prepared) = check else {
            panic!("declared base image was not ready: {check:?}");
        };
        images = prepared;
    }
    if claimed {
        runner.claim_prepared_images(id, &mut images).unwrap();
        assert!(images.claim.is_some());
    }
    assert!(runner.claim_prepared_project(id, &images).unwrap());
    assert_eq!(coordinator.image_checks.ready_queue_age_start(job), None);
    coordinator
        .image_checks
        .ready
        .insert((id.into(), None), images);
    assert_eq!(
        coordinator.image_checks.ready_queue_age_start(job),
        Some(job.submitted_ms),
        "image readiness must not reset the local job's queue age"
    );
    let job = coordinator.state.jobs.get_mut(id).unwrap();
    job.prepared_start_retries = (retries != 0).then_some(retries);
    assert_eq!(job.phase, Phase::Queued);
    assert_eq!(fake.docker(&["image", "rm", &tag]).code, 0);

    let mut tasks = std::collections::BTreeMap::new();
    crate::service::tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut None,
        true,
        Duration::from_millis(1),
    )
    .unwrap();
    assert!(tasks.contains_key(id));
    let Some(expected) = expected else {
        drain_stale_start(&mut coordinator, &runner, tasks, id);
        if claimed {
            assert_eq!(
                runner.image_claims().snapshot().unwrap().claims[id].phase,
                wrq_runner::ClaimPhase::Released,
                "the abandoned Ready claim must be released without reopening the runner"
            );
        }
        assert_eq!(coordinator.state.jobs[id].prepared_start_retries, Some(1));
        runner.maintain().unwrap();
        return;
    };
    wait_for_local_finish(&mut coordinator, &runner, &mut tasks, id, expected);
    let rebuilt = *expected == Outcome::Passed;
    assert_eq!(
        fake.calls().iter().any(|call| call.starts_with("build ")),
        rebuilt
    );
    if rebuilt {
        assert_eq!(fake.docker(&["image", "rm", &tag]).code, 0);
    } else {
        // No attempt owns the prepared project name; orphan maintenance reclaims it.
        runner.maintain().unwrap();
    }
}

fn wait_for_local_finish(
    coordinator: &mut crate::Manager<crate::SqliteStore>,
    runner: &Arc<wrq_runner::Runner>,
    tasks: &mut crate::drain::Calls,
    id: &str,
    expected: &Outcome,
) {
    if *expected == Outcome::Cancelled {
        assert!(coordinator.cancel(id, crate::service::now()).unwrap());
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        crate::service::tick(
            coordinator,
            runner,
            tasks,
            &mut None,
            true,
            Duration::from_millis(1),
        )
        .unwrap();
        let job = coordinator.state.jobs.get(id).unwrap();
        if job.phase == Phase::Ended {
            assert_eq!(job.outcome.as_ref(), Some(expected));
            assert!(coordinator.state.ledger.running().is_empty());
            assert_eq!(
                job.attempts.len(),
                usize::from(*expected == Outcome::Passed)
            );
            return;
        }
        assert!(
            Instant::now() < deadline,
            "job did not end: {:?}",
            job.phase
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
}

fn declare_fixture_base(submission: &mut crate::Submission) {
    submission
        .job_file
        .push_str("\nimage='fixture'\n[images.fixture]\ndockerfile='Dockerfile'\n");
}

fn drain_stale_start(
    coordinator: &mut crate::Manager<crate::SqliteStore>,
    runner: &wrq_runner::Runner,
    tasks: crate::drain::Calls,
    id: &str,
) {
    let mut later = crate::fixtures::container_submission("later").unwrap();
    later.job_file = later
        .job_file
        .replace("cpus=1", "cpus=2")
        .replace("memory='128MiB'", "memory='1GiB'");
    let now = crate::service::now();
    crate::fixtures::submit(coordinator, later, now).unwrap();
    assert!(coordinator.state.ledger.clone().admit_next().is_none());
    coordinator.save_now(now, "test").unwrap();
    crate::drain::drain(
        coordinator,
        tasks,
        Duration::from_secs(2),
        |attempt| panic!("unexpected runner stop mark for {attempt}"),
        |c, id, result| crate::service::observe_running(c, runner, id, result),
    )
    .unwrap();
    let mut saved = crate::Store::load(&coordinator.store).unwrap().unwrap();
    assert_eq!(
        saved.jobs[id].phase,
        Phase::Queued,
        "{:?}",
        saved.jobs[id].outcome
    );
    assert!(saved.jobs[id].attempts.is_empty());
    assert_eq!(
        super::waiting(&saved.jobs[id]).as_deref(),
        Some("preparing image again: prepared image claim is stale")
    );
    assert!(saved.ledger.running().is_empty());
    assert_eq!(
        saved.ledger.waiting_ids(),
        [wrq_core::JobId::new(id), wrq_core::JobId::new("later")]
    );
    assert!(runner.recover_attempt(id).is_err());
    let later = wrq_core::JobId::new("later");
    let grant = saved.ledger.admit_matching(|id| *id == later).unwrap();
    assert_eq!(grant.id, later);
    assert_eq!(grant.cpu_count(), 2);
    assert_eq!(grant.memory_mib, 1024);
}
