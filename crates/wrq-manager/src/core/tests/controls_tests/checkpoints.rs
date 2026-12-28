/// A cleaned attempt of `id` that ended with `outcome` and a checkpoint of its own.
fn ended_with_checkpoint(id: &str, outcome: wrq_runner::Outcome) -> wrq_runner::Attempt {
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = id.into();
    attempt.outcome = Some(outcome);
    attempt.cleaned = true;
    attempt.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: id.into(),
        recovery: wrq_runner::Recovery {
            cpus: 4,
            fingerprint: None,
        },
    });
    attempt
}

#[test]
fn only_a_paused_job_keeps_its_checkpoint_every_other_ended_job_loses_it() {
    use wrq_runner::Outcome;
    for (outcome, kept) in [
        (Outcome::Failed(2), false),
        (Outcome::Error("engine fault".into()), false),
        (Outcome::Timeout, false),
        (Outcome::Cancelled, false),
        (Outcome::Passed, false),
        (Outcome::Paused("at its cap".into()), true),
    ] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = open(dir.path());
        let id = queued(&mut coordinator);
        run(&mut coordinator, &id);
        let snapshot = dir.path().join("attempts/checkpoints").join(&id);
        std::fs::create_dir_all(&snapshot).unwrap();
        let attempt = ended_with_checkpoint(&id, outcome.clone());
        coordinator.observed(&id, Ok(attempt), false).unwrap();
        coordinator.retain_archives().unwrap();
        let job = &coordinator.state.jobs[&id];
        assert_eq!(job.checkpoint.is_some(), kept, "{outcome:?}");
        assert_eq!(snapshot.is_dir(), kept, "{outcome:?}");
        assert_eq!(job.phase == Phase::Paused, kept, "{outcome:?}");
    }
}

#[test]
fn a_checkpoint_an_older_state_left_on_an_ended_job_is_pruned() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    run(&mut coordinator, &id);
    let snapshot = dir.path().join("attempts/checkpoints").join(&id);
    std::fs::create_dir_all(&snapshot).unwrap();
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.phase = Phase::Ended;
    job.outcome = Some(wrq_runner::Outcome::Failed(1));
    job.checkpoint = ended_with_checkpoint(&id, wrq_runner::Outcome::Passed).checkpoint;
    coordinator.retain_archives().unwrap();
    assert!(!snapshot.exists());
}

/// Attempt `number` of `id` ends paused with a snapshot of `bytes` bytes of its own, as the
/// runner leaves it; the next maintenance pass follows.
fn pause_at_a_checkpoint(
    coordinator: &mut Manager<SqliteStore>,
    root: &std::path::Path,
    id: &str,
    number: u64,
    bytes: usize,
) {
    let name = coordinator.state.jobs[id].attempt_id_at(number);
    let snapshot = root.join("attempts/checkpoints").join(&name);
    std::fs::create_dir_all(&snapshot).unwrap();
    std::fs::write(snapshot.join("data"), vec![0; bytes]).unwrap();
    let mut attempt =
        ended_with_checkpoint(&name, wrq_runner::Outcome::Paused("at its cap".into()));
    attempt.checkpoint_bytes = Some(bytes as u64);
    coordinator.observed(id, Ok(attempt), false).unwrap();
    coordinator.retain_archives().unwrap();
}

/// `wrq tla resume`, then the admission.
fn resume(coordinator: &mut Manager<SqliteStore>, id: &str) {
    coordinator.handle(&control("resume", id), 1).unwrap();
    assert_eq!(coordinator.state.jobs[id].queued_since(), 1);
    run(coordinator, id);
}

/// The attempts that still have a snapshot, sorted.
fn snapshots(root: &std::path::Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(root.join("attempts/checkpoints"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_job_resumed_twice_keeps_only_its_newest_checkpoint_and_says_its_size() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    run(&mut coordinator, &id);
    pause_at_a_checkpoint(&mut coordinator, dir.path(), &id, 0, 10);
    assert_eq!(snapshots(dir.path()), std::slice::from_ref(&id));
    resume(&mut coordinator, &id);
    assert_eq!(
        snapshots(dir.path()),
        std::slice::from_ref(&id),
        "the checkpoint it resumes from stays while the new attempt runs"
    );
    pause_at_a_checkpoint(&mut coordinator, dir.path(), &id, 1, 20);
    assert_eq!(snapshots(dir.path()), [format!("{id}-1")]);
    resume(&mut coordinator, &id);
    pause_at_a_checkpoint(&mut coordinator, dir.path(), &id, 2, 30);
    assert_eq!(snapshots(dir.path()), [format!("{id}-2")]);
    let job = &coordinator.state.jobs[&id];
    assert_eq!(job.phase, Phase::Paused);
    assert_eq!(job.checkpoint_bytes, Some(30));
    let status = serde_json::to_value(job).unwrap();
    assert_eq!(status["checkpoint_bytes"], 30, "wrq status --json");
    resume(&mut coordinator, &id);
    let mut passed = crate::pool_service_tests::ended_attempt();
    passed.id = format!("{id}-3");
    passed.cleaned = true;
    coordinator.observed(&id, Ok(passed), false).unwrap();
    coordinator.retain_archives().unwrap();
    assert_eq!(snapshots(dir.path()), Vec::<String>::new());
    assert_eq!(coordinator.state.jobs[&id].checkpoint_bytes, None);
}

#[test]
fn a_resumed_attempt_with_no_complete_checkpoint_keeps_the_last_complete_one() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    run(&mut coordinator, &id);
    pause_at_a_checkpoint(&mut coordinator, dir.path(), &id, 0, 10);
    resume(&mut coordinator, &id);
    let mut failed = crate::pool_service_tests::ended_attempt();
    failed.id = format!("{id}-1");
    failed.cleaned = true;
    failed.outcome = Some(wrq_runner::Outcome::Error(
        "cap reached but no complete checkpoint was retained".into(),
    ));
    coordinator.observed(&id, Ok(failed), false).unwrap();
    coordinator.retain_archives().unwrap();
    let job = &coordinator.state.jobs[&id];
    assert_eq!(job.phase, Phase::Paused);
    assert_eq!(job.checkpoint.as_ref().unwrap().attempt, id);
    assert_eq!(job.checkpoint_bytes, Some(10));
    assert_eq!(snapshots(dir.path()), std::slice::from_ref(&id));
}
