#[test]
fn start_confirmation_deadline_file_faults_are_not_treated_as_absence() {
    use crate::{Error, Runner, RunnerConfig};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Runner::open(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let id = "deadline-io";
    let installed = runner.directory(id).join("start-confirm-deadline.sqlite");
    std::fs::create_dir_all(&installed).unwrap();
    std::fs::write(runner.staged_start_confirmation(id), "1").unwrap();

    assert!(matches!(
        runner.install_start_confirmation(id),
        Err(Error::Io(_))
    ));
    assert!(matches!(
        runner.check_start_confirmation(id),
        Err(Error::Io(_))
    ));
}

#[test]
fn start_confirmation_retry_cannot_renew_a_staged_deadline() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    let id = "unconfirmed";
    let received = runner.start_clock.1;
    runner.stage_start_confirmation(id, received, 0).unwrap();
    runner
        .stage_start_confirmation(id, received, u64::MAX)
        .unwrap();
    std::fs::create_dir(runner.directory(id)).unwrap();
    runner.install_start_confirmation(id).unwrap();
    assert!(matches!(
        runner.check_start_confirmation(id),
        Err(crate::Error::Invalid(_))
    ));
}

#[test]
fn prepared_start_confirmation_receipt_cannot_survive_runner_restart() {
    use crate::{Runner, RunnerConfig};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let open = || Runner::open(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let runner = open();
    let id = "budget";
    std::fs::create_dir(runner.directory(id)).unwrap();
    runner
        .stage_start_confirmation(id, std::time::Instant::now(), 60)
        .unwrap();
    runner.install_start_confirmation(id).unwrap();
    runner.check_start_confirmation(id).unwrap();
    drop(runner);

    let reopened = open();
    reopened
        .stage_start_confirmation(id, std::time::Instant::now(), 60)
        .unwrap();
    assert!(reopened
        .check_start_confirmation(id)
        .unwrap_err()
        .to_string()
        .contains("receipt lost on restart"));
    reopened
        .check_start_confirmation("legacy-without-budget")
        .unwrap();
}

// r[verify cluster.placement-prepare]
// r[verify cluster.placement-abandon]
#[test]
fn placement_prepare_creates_without_starting_and_survives_restart() {
    use crate::{Outcome, Phase, RunRequest, Runner};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let attempts = root.join("attempts");
    let runner = Runner::new(attempts.clone(), Default::default()).unwrap();
    std::fs::write(
        root.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let request = || RunRequest {
        id: "prepared",
        tree: &root,
        job: file.job("probe").unwrap(),
        cpu_ids: &[0],
        args: &[],
        project: "test",
        worktree: "/test",
        owner: None,
        tests_pool: None,
    };
    let prepared = runner
        .prepare_placement(request(), crate::runner::now() + 60_000)
        .unwrap();
    let [container]: [String; 1] = runner.resources("prepared").unwrap().try_into().unwrap();
    let inspect = fake.docker(&["container", "inspect", &container]);
    let object: serde_json::Value = serde_json::from_str(&inspect.text()).unwrap();
    let runner = Runner::open(attempts, Default::default()).unwrap();
    let recovered = runner.poll("prepared").unwrap();
    let replay = runner.prepare_placement(request(), crate::runner::now() + 60_000);
    let started = fake.calls().iter().any(|call| call.contains(" start job"));
    let legacy = runner.start(request());
    let cancelled = runner.cancel("prepared").unwrap();
    assert!(!started, "preparation must not invoke Compose start");
    assert_eq!(prepared.phase, Phase::Queued);
    assert_eq!(object[0]["State"]["Status"], "created");
    assert_eq!(prepared.started_ms, 0, "the attempt clock is not running");
    assert_eq!(runner.placement_deadline("prepared").unwrap(), None);
    assert_eq!(prepared, recovered);
    assert_eq!(replay.unwrap(), recovered);
    assert!(legacy.is_err(), "legacy start cannot launch a preparation");
    assert_eq!(cancelled.outcome, Some(Outcome::Cancelled));
    assert!(cancelled.cleaned);
    assert!(Runner::placement_cancelled_before_launch(&cancelled));
    assert!(runner
        .launch_placement("prepared", runner.instance(), u64::MAX)
        .unwrap_err()
        .to_string()
        .contains("not prepared"));
    assert!(runner.resources("prepared").unwrap().is_empty());

    let abandoned_request = || RunRequest {
        id: "abandoned",
        ..request()
    };
    assert!(runner.prepare_placement(abandoned_request(), 1).is_err());
    assert!(runner.resources("abandoned").unwrap().is_empty());
    let mut abandoned = runner
        .prepare_placement(abandoned_request(), crate::runner::now() + 60_000)
        .unwrap();
    abandoned.placement_prepare_until_ms = Some(wrq_core::UnixMillis::from_millis(1));
    runner.save(&abandoned).unwrap();
    let expired = runner.poll("abandoned").unwrap();
    assert!(expired.cleaned);
    assert_eq!(expired.started_ms, 0);
    assert!(runner.resources("abandoned").unwrap().is_empty());
    assert!(runner.discard_unlaunched_placement("abandoned").unwrap());
    let discarded_request = RunRequest {
        id: "discarded",
        ..request()
    };
    runner
        .prepare_placement(discarded_request, crate::runner::now() + 60_000)
        .unwrap();
    assert!(runner.discard_unlaunched_placement("discarded").unwrap());
    assert!(runner.resources("discarded").unwrap().is_empty());
    let until = crate::runner::now() + 60_000;
    assert!(runner
        .launch_placement("discarded", runner.instance(), until)
        .unwrap_err()
        .to_string()
        .contains("not prepared"));

    let expired_request = RunRequest {
        id: "stale",
        ..request()
    };
    let mut stale = runner
        .prepare_placement(expired_request, crate::runner::now() + 60_000)
        .unwrap();
    stale.placement_prepare_until_ms = Some(wrq_core::UnixMillis::from_millis(1));
    runner.save(&stale).unwrap();
    let rejected = runner
        .launch_placement("stale", runner.instance(), until)
        .unwrap();
    assert!(rejected.cleaned);
    assert_eq!(rejected.started_ms, 0);

    let expiry = root.join("placement-expiry");
    std::fs::create_dir(&expiry).unwrap();
    let ready = expiry.join("settlement-ready");
    std::fs::write(
        &ready,
        format!(
            "{}\n{}",
            runner.instance(),
            fake.docker(&["info", "--format", "{{.DockerRootDir}}"])
                .text()
                .trim()
        ),
    )
    .unwrap();
    let ready = std::fs::OpenOptions::new().write(true).open(ready).unwrap();
    ready.try_lock().unwrap();
    let failed_request = RunRequest {
        id: "failed",
        ..request()
    };
    runner.prepare_placement(failed_request, until).unwrap();
    let [id]: [String; 1] = runner.resources("failed").unwrap().try_into().unwrap();
    assert_eq!(fake.docker(&["container", "rm", "--force", &id]).code, 0);
    let failed = runner
        .launch_placement("failed", runner.instance(), until)
        .unwrap();
    assert!(failed.cleaned);
    assert!(
        matches!(failed.outcome, Some(Outcome::Error(message)) if message.contains("compose start failed"))
    );
}

// r[verify cluster.placement-create]
#[test]
fn placement_prepare_interrupted_create_is_cleaned_without_replay() {
    use crate::{model::PlacementPreparation, Outcome, RunRequest, Runner};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let attempts = root.join("attempts");
    let runner = Runner::new(attempts.clone(), Default::default()).unwrap();
    std::fs::write(
        root.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let request = || RunRequest {
        id: "interrupted",
        tree: &root,
        job: file.job("probe").unwrap(),
        cpu_ids: &[0],
        args: &[],
        project: "test",
        worktree: "/test",
        owner: None,
        tests_pool: None,
    };
    // Simulate losing the client reply on the create call, then reopen the runner from
    // the durable in-flight snapshot.
    fake.on_call(move |_engine, op| {
        if op.starts_with("compose ") && op.ends_with(" create --no-build --pull never job") {
            return Some(Err(std::io::Error::other("lost create reply")));
        }
        None
    });
    let lost_reply = runner
        .prepare_placement(request(), crate::runner::now() + 60_000)
        .unwrap();
    fake.clear_hook();
    let mut interrupted = lost_reply.clone();
    interrupted.phase = crate::Phase::Queued;
    interrupted.outcome = None;
    interrupted.ended_ms = None;
    interrupted.placement_preparation = Some(PlacementPreparation::Preparing);
    interrupted.prepared_create_settled = false;
    runner.save(&interrupted).unwrap();
    let runner = Runner::open(attempts, Default::default()).unwrap();
    let attempt = runner.attempt("interrupted").unwrap();
    assert_eq!(
        attempt.placement_preparation,
        Some(PlacementPreparation::Preparing)
    );
    assert!(!attempt.prepared_create_settled);
    assert!(!lost_reply.cleaned);
    let ended = runner
        .prepare_placement(request(), crate::runner::now() + 60_000)
        .unwrap();
    assert!(!fake
        .calls()
        .iter()
        .any(|call| call.contains(" create --no-build --pull never job")));
    assert_eq!(
        ended.outcome,
        Some(Outcome::Error("placement preparation interrupted".into()))
    );
    runner
        .compose(
            &attempt,
            &["create", "--no-build", "--pull", "never", "job"],
        )
        .unwrap();
    let same_boot = runner
        .prepare_placement(request(), crate::runner::now() + 60_000)
        .unwrap();
    let live = runner.resources("interrupted").unwrap();
    let mut previous_boot = runner.attempt("interrupted").unwrap();
    previous_boot.boot_id = "previous-boot".into();
    runner.save(&previous_boot).unwrap();
    let reconciled = runner.prepare_placement(request(), crate::runner::now() + 60_000);
    let remaining = runner.resources("interrupted").unwrap();
    // Clean up explicitly on the broken implementation as well, so it fails on the proof.
    for container in &remaining {
        assert_eq!(
            fake.docker(&["container", "rm", "--force", container]).code,
            0
        );
    }
    assert!(
        !ended.cleaned,
        "absence on the same boot is not cleanup proof"
    );
    assert!(!same_boot.cleaned);
    assert_eq!(live.len(), 1);
    let reconciled = reconciled.unwrap();
    assert!(reconciled.cleaned);
    assert!(reconciled.prepared_create_settled);
    assert!(remaining.is_empty());
}

#[test]
fn placement_prepare_refuses_legacy_attempts_grants_and_foreign_tools_probes() {
    use crate::{RunRequest, Runner};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runner = Runner::new(root.join("attempts"), Default::default()).unwrap();
    std::fs::write(
        root.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let request = |id| RunRequest {
        id,
        tree: &root,
        job: file.job("probe").unwrap(),
        cpu_ids: &[0],
        args: &[],
        project: "test",
        worktree: "/test",
        owner: None,
        tests_pool: None,
    };
    runner.start(request("legacy")).unwrap();
    let refusal = runner.prepare_placement(request("legacy"), crate::runner::now() + 60_000);
    let containers = runner.resources("legacy").unwrap();
    let disposable = runner.discard_unlaunched_placement("legacy");
    let remaining = runner.resources("legacy").unwrap();
    let phase = runner.attempt("legacy").unwrap().phase;
    runner.cancel("legacy").unwrap();
    assert!(
        disposable.unwrap(),
        "legacy attempts need no preparation cleanup"
    );
    assert_eq!(phase, crate::Phase::Running);
    assert_eq!(
        remaining, containers,
        "discard must leave legacy containers alone"
    );

    std::fs::create_dir_all(runner.directory("corrupt-legacy")).unwrap();
    let _ = crate::SqliteAttemptDb::open(&root.join("attempts")).unwrap();
    let conn = rusqlite::Connection::open(root.join("attempts/attempts.sqlite")).unwrap();
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms) VALUES ('corrupt-legacy', 'invalid', 0, 0, 0, 1)",
        [],
    )
    .unwrap();
    let error = runner
        .discard_unlaunched_placement("corrupt-legacy")
        .unwrap_err();
    assert!(
        error.to_string().contains("invalid attempt phase"),
        "{error}"
    );
    assert!(refusal
        .unwrap_err()
        .to_string()
        .contains("was not made by placement preparation"));

    let foreign = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\nimage='minimal'\ntools=true\n[images.minimal]\ndockerfile='Dockerfile'\n").unwrap();
    assert!(runner
        .prepare_placement(
            RunRequest {
                job: foreign.job("probe").unwrap(),
                ..request("foreign")
            },
            u64::MAX
        )
        .unwrap_err()
        .to_string()
        .contains("foreign-tools probe"));

    let expiry = root.join("placement-expiry");
    std::fs::create_dir(&expiry).unwrap();
    Runner::write_placement_lease_fixture(
        &expiry,
        "granted",
        &runner.config().host,
        runner.instance(),
        "/engine",
        crate::runner::now() + 60_000,
    )
    .unwrap();
    let calls = fake.calls();
    assert!(runner
        .prepare_placement(request("granted"), crate::runner::now() + 60_000)
        .unwrap_err()
        .to_string()
        .contains("after installing a placement grant"));
    assert_eq!(fake.calls(), calls);
}

#[test]
fn placement_lease_delayed_create_cannot_start_after_stop_proof() {
    placement_launch_race(false, "placement lease expired");
}

#[test]
fn placement_lease_delayed_start_cannot_recreate_after_stop_proof() {
    placement_launch_race(true, "docker compose start failed");
}

fn placement_launch_race(during_start: bool, expected_error: &str) {
    use crate::{runner::now, RunRequest, Runner};
    use std::fs;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runner = Runner::new(root.join("attempts"), Default::default()).unwrap();
    let expiry = root.join("placement-expiry");
    fs::create_dir(&expiry).unwrap();
    let engine = fake.docker(&["info", "--format", "{{.DockerRootDir}}"]);
    assert_eq!(engine.code, 0);
    let ready_path = expiry.join("settlement-ready");
    fs::write(
        &ready_path,
        format!("{}\n{}", runner.instance(), engine.text().trim()),
    )
    .unwrap();
    let ready = fs::OpenOptions::new()
        .write(true)
        .open(&ready_path)
        .unwrap();
    ready.try_lock().unwrap();
    let lease = Runner::write_placement_lease_fixture(
        &expiry,
        "leased",
        &runner.config().host,
        runner.instance(),
        engine.text().trim(),
        now() + 30_000,
    )
    .unwrap();
    let action = if during_start { " start " } else { " create " };
    let lease_hook = lease.clone();
    fake.on_call(move |engine, op| {
        if op.starts_with("compose ") && op.contains(action) {
            if during_start {
                let _ = engine.docker(&["container", "rm", "--force", "wrq-leased-job-1"]);
            }
            crate::snapshot_db::update(&lease_hook, |db| {
                db.execute_batch("UPDATE placement_lease SET deadline_ms=1, sealed=1, verified_ms=2")
            })
            .unwrap();
        }
        None
    });
    fs::write(
        root.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "leased",
            tree: &root,
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    if attempt.outcome.is_none() {
        runner.cancel("leased").unwrap();
    }
    let verified = crate::snapshot_db::load(&lease, |db| {
        db.query_row("SELECT verified_ms FROM placement_lease", [], |row| {
            row.get::<_, Option<i64>>(0)
        })
    })
    .unwrap();
    assert_eq!(
        verified,
        Some(2),
        "Compose {action} did not reach the simulated expiry"
    );
    assert!(
        matches!(attempt.outcome, Some(crate::Outcome::Error(ref error)) if error.contains(expected_error)),
        "{attempt:?}"
    );
    if during_start {
        assert!(runner.resources("leased").unwrap().is_empty());
    }
}
