use super::start_local_job;
use std::{collections::BTreeMap, fs, process::Command};
use wrq_runner::{ClaimPhase, PreparedImages, Runner};

#[test]
fn admission_blocker_age_advances_without_restarting_the_pass() {
    use std::time::Duration;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    super::admission_blocker(&mut coordinator, false, false).unwrap();
    let since = coordinator.admission_wait.as_ref().unwrap().since;
    let (_, upkeep) = super::admission_blocker(&mut coordinator, false, false).unwrap();
    assert!(upkeep);
    let wait = coordinator.admission_wait.as_ref().unwrap();
    assert_eq!(wait.since, since);
    assert_eq!(
        wait.line(since + Duration::from_secs(192)),
        "Not building: waiting for maintenance (runner upkeep, 3 m 12 s)"
    );
    assert!(super::admission_blocker(&mut coordinator, true, false).is_none());
    assert!(coordinator.admission_wait.is_none());
}

#[test]
fn start_confirmation_deadline_requeues_and_refuses_old_attempt() {
    use wrq_runner::Phase;
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(temp.path()).unwrap();
    let mut config = coordinator.state.ledger.config().clone();
    config.admit_by_load.start_confirm_secs = 120;
    coordinator.state.ledger.reload(config);
    let grant = 1_000;
    let deadline = grant + 120_000;
    let admission = coordinator
        .state
        .ledger
        .admit_if(|_| true, |_| true, || (None, grant))
        .unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = Phase::Running;
    job.record_admission(&admission, None, None);
    let mut pending = crate::pool_service_tests::ended_attempt();
    pending.phase = Phase::Queued;
    coordinator
        .receive_observation("job-1", Ok(pending), false)
        .unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Running);
    let proof = [wrq_core::JobId::new("job-1")].into();
    assert_eq!(
        coordinator
            .requeue_closed_starts(deadline - 1, &proof)
            .unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        coordinator.requeue_closed_starts(deadline, &proof).unwrap(),
        ["job-1"]
    );
    let job = &coordinator.state.jobs["job-1"];
    assert_eq!(job.phase, Phase::Queued);
    assert_eq!(job.attempt_number, 1);
    assert_eq!(
        coordinator.state.queued_reason(job).as_deref(),
        Some("start not confirmed after 120 s")
    );
    coordinator.state.service_waits.insert(
        wrq_core::JobId::new("job-1"),
        "waiting for first image check".into(),
    );
    let job = &coordinator.state.jobs["job-1"];
    assert_eq!(
        coordinator.state.queued_reason(job).as_deref(),
        Some("waiting for first image check; start not confirmed after 120 s")
    );
    let mut late = crate::pool_service_tests::ended_attempt();
    late.id = "job-1".into();
    coordinator
        .receive_observation("job-1", Ok(late), true)
        .unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Queued);
    assert_eq!(coordinator.state.ledger.running(), []);

    let retry = coordinator
        .state
        .ledger
        .admit_if(|_| true, |_| true, || (None, deadline))
        .unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = Phase::Running;
    job.record_admission(&retry, None, None);
    let mut late = crate::pool_service_tests::ended_attempt();
    late.cleaned = true;
    coordinator
        .receive_observation("job-1", Ok(late), true)
        .unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Running);
    assert_eq!(coordinator.state.jobs["job-1"].attempt_id(), "job-1-1");

    // A cancellation concurrent with the unconfirmed retry wins over requeue.
    coordinator.cancel("job-1", deadline + 1).unwrap();
    assert_eq!(
        coordinator
            .requeue_closed_starts(deadline + 120_000, &proof)
            .unwrap(),
        ["job-1"]
    );
    assert_eq!(
        coordinator.state.jobs["job-1"].outcome,
        Some(wrq_runner::Outcome::Cancelled)
    );
}

#[test]
fn start_confirmation_deadline_refuses_terminal_report_after_the_expiry_scan() {
    use wrq_runner::Phase;
    let _fake = wrq_runner::MockEngine::install();
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Runner::open(
        temp.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let mut coordinator = crate::fixtures::basic(temp.path()).unwrap();
    let mut config = coordinator.state.ledger.config().clone();
    config.admit_by_load.start_confirm_secs = 120;
    coordinator.state.ledger.reload(config);
    let deadline = super::now();
    let admission = coordinator
        .state
        .ledger
        .admit_if(|_| true, |_| true, || (None, deadline - 120_000))
        .unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = Phase::Running;
    job.record_admission(&admission, None, None);
    job.start_confirmation_instance = Some(runner.instance().into());

    // The scan runs just before the deadline; the local service collects the report at or after it.
    let proof = [wrq_core::JobId::new("job-1")].into();
    assert_eq!(
        coordinator
            .requeue_closed_starts(deadline - 1, &proof)
            .unwrap(),
        Vec::<String>::new()
    );
    let mut report = crate::pool_service_tests::ended_attempt();
    report.cleaned = true;
    report.level_facts.push(wrq_runner::RunnerFact::Level {
        sequence: 1,
        record: crate::level_facts_tests::record("state", 1),
    });
    super::observe_running(&mut coordinator, &runner, "job-1", Ok(report)).unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Running);
    assert_eq!(
        crate::Store::levels(&coordinator.store, "job-1").unwrap(),
        []
    );
    assert_eq!(
        coordinator.requeue_closed_starts(deadline, &proof).unwrap(),
        ["job-1"]
    );
    assert_eq!(coordinator.state.jobs["job-1"].attempt_number, 1);
}

#[test]
fn start_confirmation_deadline_local_close_fences_a_grant_without_start() {
    assert_local_close(false);
}

#[test]
fn start_confirmation_deadline_local_close_settles_uncertain_create_after_reboot() {
    assert_local_close(true);
}

fn assert_local_close(pending_create: bool) {
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Arc::new(
        Runner::open(
            root.path().join("attempts"),
            wrq_runner::RunnerConfig::default(),
        )
        .unwrap(),
    );
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator.local_host = Some(runner.config().host.clone());
    let ledger = &mut coordinator.state.ledger;
    let mut config = ledger.config().clone();
    config.admit_by_load.start_confirm_secs = 120;
    ledger.reload(config);
    let admission = ledger
        .admit_if(|_| true, |_| true, || (None, 1_000))
        .unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = wrq_runner::Phase::Running;
    job.record_admission(&admission, None, None);
    crate::start_confirmation::bind_grant(ledger, job, Some(runner.instance()));
    if pending_create {
        fs::write(root.path().join("attempts/lent-create-job-1"), "prior-boot").unwrap();
    }
    // Neither startup recovery nor an outstanding local start can race an absence proof.
    coordinator.recovering = Some(1);
    super::request_local_start_proofs(&mut coordinator, &runner, &BTreeMap::new(), 121_000);
    assert!(coordinator.start_proofs.is_empty());
    coordinator.recovering = None;
    let (done, outstanding) = std::sync::mpsc::channel();
    let start_call = std::thread::spawn(move || {
        outstanding.recv_timeout(Duration::from_secs(2)).unwrap();
        Err(anyhow::anyhow!("start did not run"))
    });
    let calls = BTreeMap::from([("job-1".into(), start_call)]);
    super::request_local_start_proofs(&mut coordinator, &runner, &calls, 121_000);
    assert!(coordinator.start_proofs.is_empty());
    assert!(!crate::runner_service::start_closed(root.path(), "job-1").unwrap());
    done.send(()).unwrap();
    let (_, start_call) = calls.into_iter().next().unwrap();
    assert!(start_call.join().unwrap().is_err());

    super::request_local_start_proofs(&mut coordinator, &runner, &BTreeMap::new(), 121_000);
    let start = Instant::now();
    while !coordinator.start_proofs["job-1"].1.is_finished() {
        assert!(start.elapsed() < Duration::from_secs(2));
        std::thread::yield_now();
    }
    assert_eq!(
        coordinator.collect_start_proofs(121_000).unwrap(),
        ["job-1"]
    );
    assert!(crate::runner_service::start_closed(root.path(), "job-1").unwrap());
    assert!(coordinator.state.ledger.running().is_empty());
    assert_eq!(coordinator.state.jobs["job-1"].attempt_id(), "job-1-1");
}

#[test]
fn start_confirmation_deadline_is_disarmed_when_reopened_disabled() {
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(temp.path()).unwrap();
    let mut disabled = coordinator.state.ledger.config().clone();
    disabled.admit_by_load.start_confirm_secs = 0;
    let mut enabled = disabled.clone();
    enabled.admit_by_load.start_confirm_secs = 120;
    coordinator.state.ledger.reload(enabled);
    let admission = coordinator
        .state
        .ledger
        .admit_if(|_| true, |_| true, || (None, 1_000))
        .unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = wrq_runner::Phase::Running;
    job.record_admission(&admission, None, None);
    coordinator.save_now(1_000, "test").unwrap();
    drop(coordinator);

    let mut reopened = crate::Manager::open(
        crate::SqliteStore::open(&temp.path().join("state.sqlite")).unwrap(),
        temp.path().into(),
        disabled,
        120_000,
    )
    .unwrap();
    assert_eq!(
        reopened
            .requeue_closed_starts(121_000, &[wrq_core::JobId::new("job-1")].into())
            .unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(reopened.state.ledger.running(), [admission]);
    assert_eq!(reopened.state.jobs["job-1"].attempt_number, 0);
}

#[test]
fn numbered_local_retry_uses_its_own_prepared_image_claim() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut coordinator = crate::fixtures::basic(&root).unwrap();
    let admission = coordinator.state.ledger.admit_next().unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.attempt_number = 1;
    job.cpu_ids = admission.cpus.clone();
    job.tree = root.join("tree");
    fs::create_dir(&job.tree).unwrap();
    fs::write(
        job.tree.join("compose.yml"),
        "services:\n  job:\n    build: .\n    command: ['sleep', '300']\n",
    )
    .unwrap();
    fs::write(job.tree.join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
    let runner = std::sync::Arc::new(
        Runner::open(
            root.join("attempts"),
            wrq_runner::RunnerConfig {
                orphan_grace: std::time::Duration::ZERO,
                ..wrq_runner::RunnerConfig::default()
            },
        )
        .unwrap(),
    );
    let file = wrq_core::JobFile::parse_saved(&job.job_file).unwrap();
    let id = job.attempt_id();
    let (expected, inputs) = runner
        .resolve_images(&job.tree, file.job(&job.name).unwrap(), &id)
        .unwrap();
    let tag = inputs["job"].image(runner.instance());
    fake.image_with_labels(
        &tag,
        &root,
        BTreeMap::from([
            ("wrq.managed".into(), "true".into()),
            ("wrq.component".into(), "job".into()),
            ("wrq.image.runner".into(), runner.instance().into()),
        ]),
    );
    let (checked, _, _) = crate::image_admission::local(
        std::sync::Arc::clone(&runner),
        job.clone(),
        None,
        crate::build_log::Cursors::default(),
        None,
    )
    .join()
    .unwrap()
    .unwrap();
    let crate::image_admission::Check::Ready(images) = checked else {
        panic!("expected ready image: {checked:?}")
    };
    assert_eq!(images.project, expected.project);
    coordinator
        .state
        .jobs
        .get_mut(&job.id)
        .unwrap()
        .attempt_number = job.attempt_number;
    let retained = images.clone();
    coordinator.image_checks.track(&job, || {
        std::thread::spawn(move || {
            Ok((
                crate::image_admission::Check::Ready(retained),
                Vec::new(),
                None,
            ))
        })
    });
    let mut upkeep = None;
    super::start_upkeep(&coordinator, &runner, &mut upkeep, true, true, false);
    upkeep.unwrap().join().unwrap().unwrap();
    let reserved = fake.docker(&["volume", "inspect", &images.project]);
    assert_eq!(
        reserved.code, 0,
        "upkeep removed the numbered project's reservation"
    );
    let expired = start_local_job(
        coordinator.forge,
        &runner,
        &job,
        &admission,
        None,
        Some(images.clone()),
        &coordinator.admission_lock,
        Some(super::now_unix()),
    )
    .unwrap_err();
    assert!(expired
        .to_string()
        .contains("start confirmation window elapsed"));
    assert!(runner.resources(&id).unwrap().is_empty());
    let attempt = start_local_job(
        coordinator.forge,
        &runner,
        &job,
        &admission,
        None,
        Some(images),
        &coordinator.admission_lock,
        Some(super::now_unix().saturating_add(std::time::Duration::from_secs(60))),
    )
    .unwrap();
    assert_eq!(attempt.id, id);
    assert_eq!(
        attempt.phase,
        wrq_runner::Phase::Running,
        "{:?}",
        attempt.outcome
    );
    assert_eq!(
        runner.image_claims().snapshot().unwrap().claims[&id].phase,
        ClaimPhase::Starting
    );
    runner.cancel(&id).unwrap();
    assert_eq!(
        runner.image_claims().snapshot().unwrap().claims[&id].phase,
        ClaimPhase::Released
    );
}

#[test]
fn release_fault_keeps_the_original_local_start_error() {
    // Capture the service diagnostic without replacing process-wide stderr in the test suite.
    const CHILD: &str = "WRQ_TEST_LOCAL_START_RELEASE_FAULT";
    if std::env::var_os(CHILD).is_some() {
        fail_start_and_claim_release();
        return;
    }
    let output = Command::new("timeout")
        .args(["-k", "1", "3"])
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "core::service::start_tests::release_fault_keeps_the_original_local_start_error",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("wrq: job job-1: could not release Ready image claim:"),
        "{stderr}"
    );
}

fn fail_start_and_claim_release() {
    let _fake = wrq_runner::MockEngine::install();
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut coordinator = crate::fixtures::basic(&root).unwrap();
    let admission = coordinator.state.ledger.admit_next().unwrap();
    let job = &coordinator.state.jobs["job-1"];
    let runner_root = root.join("attempts");
    let runner = Runner::open(runner_root.clone(), Default::default()).unwrap();
    let key = "a".repeat(64);
    let claim = runner
        .image_claims()
        .ready(&job.id, || {
            Ok(BTreeMap::from([(key.clone(), format!("sha256:{key}"))]))
        })
        .unwrap();
    let images = PreparedImages {
        keys: BTreeMap::from([("job".into(), key)]),
        claim: Some(claim),
        ..Default::default()
    };
    let compose = job.tree.join("compose.yml");
    fs::remove_file(&compose).unwrap();
    let claims = runner_root.join("image-claims.sqlite");
    let backup = claims.with_extension("backup");
    fs::rename(&claims, &backup).unwrap();
    fs::create_dir(&claims).unwrap();
    let error = start_local_job(
        coordinator.forge,
        &runner,
        job,
        &admission,
        None,
        Some(images),
        &coordinator.admission_lock,
        None,
    )
    .unwrap_err();
    assert!(
        matches!(error.downcast_ref::<wrq_runner::Error>(),
            Some(wrq_runner::Error::Compose(wrq_core::ComposeError::Read { file, source }))
                if file == &compose && source.kind() == std::io::ErrorKind::NotFound),
        "{error:#}"
    );
    assert!(!runner.has_attempt(&job.id).unwrap());

    // Recovery retires the abandoned claim once storage is available again.
    fs::remove_dir(&claims).unwrap();
    fs::rename(backup, claims).unwrap();
    assert_eq!(
        runner.image_claims().snapshot().unwrap().claims[&job.id].phase,
        ClaimPhase::Ready
    );
    drop(runner);
    let recovered = Runner::open(runner_root, Default::default()).unwrap();
    assert!(!recovered
        .image_claims()
        .snapshot()
        .unwrap()
        .claims
        .contains_key(&job.id));
}
