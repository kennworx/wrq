// r[verify storage.archive-expiry]
#[test]
fn docker_runner_drops_the_archives_of_ended_unexpired_attempts() {
    let _docker = wrq_runner::MockEngine::install();
    let directory = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(directory.path()).unwrap();
    let (config, _created) = crate::service_tests::ended_job(&root, true);
    let runner = wrq_runner::Runner::new(root.join("attempts"), config).unwrap();
    let tree = runner.recover_attempt("job-1").unwrap().tree;
    // A runner on another host holds its own copy of the input, which it drops at the next
    // pass although the attempt's record stays within retention.
    fs::create_dir_all(&tree).unwrap();
    fs::write(tree.with_extension("tar.gz"), "input").unwrap();
    let orphan = root.join("archives/unreferenced");
    fs::create_dir(&orphan).unwrap();
    fs::write(orphan.with_extension("tar.gz"), "unreferenced input").unwrap();
    crate::input_retention_tests::age_archive(&orphan);
    crate::input_retention_tests::age_archive(&tree);
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(runner.recover_attempt("job-1").is_ok(), "the record stays");
    assert!(!tree.exists(), "an ended attempt keeps no input tree");
    assert!(!tree.with_extension("tar.gz").exists());
    assert!(!orphan.exists());
    assert!(!orphan.with_extension("tar.gz").exists());
}

// r[verify storage.checkpoint-protection]
#[test]
fn docker_runner_pruning_keeps_a_checkpoint_the_coordinator_references_without_an_attempt() {
    let _docker = wrq_runner::MockEngine::install();
    let directory = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(directory.path()).unwrap();
    let config = wrq_runner::RunnerConfig {
        host: format!("prune-{}", root.file_name().unwrap().to_string_lossy()),
        ..Default::default()
    };
    let runner = wrq_runner::Runner::new(root.join("attempts"), config).unwrap();
    // A reference outlives the runner's record of the attempt: the coordinator still pins it.
    let referenced = root.join("attempts/checkpoints/referenced");
    let unreferenced = root.join("attempts/checkpoints/unreferenced");
    fs::create_dir_all(&referenced).unwrap();
    fs::create_dir(&unreferenced).unwrap();
    crate::runner_service::save_checkpoint_references(
        &root,
        &std::collections::BTreeSet::from(["referenced".to_owned()]),
    )
    .unwrap();
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(referenced.is_dir(), "a referenced checkpoint must be kept");
    assert!(!unreferenced.exists());
}

// r[verify storage.checkpoint-protection]
// r[verify storage.checkpoint-retirement]
#[test]
fn docker_runner_pruning_protects_active_and_expired_checkpoint_references() {
    let _docker = wrq_runner::MockEngine::install();
    let directory = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(directory.path()).unwrap();
    let config = wrq_runner::RunnerConfig {
        retention_age: Duration::ZERO,
        archive_retention_age: Duration::ZERO,
        disk_floor: 0,
        ..Default::default()
    };
    let runner = wrq_runner::Runner::new(root.join("attempts"), config.clone()).unwrap();
    crate::runner_service::save_checkpoint_references(&root, &std::collections::BTreeSet::new())
        .unwrap();
    let mut attempt = crate::pool_service_tests::ended_attempt();
    crate::runner_service::protect_attempt(&root, &attempt.id).unwrap();
    attempt.phase = wrq_runner::Phase::Running;
    attempt.cleaned = true;
    attempt.tree = root.join("archives/input");
    fs::create_dir_all(&attempt.tree).unwrap();
    fs::write(attempt.tree.with_extension("tar.gz"), "kept input archive").unwrap();
    fs::create_dir_all(runner.directory(&attempt.id)).unwrap();
    wrq_runner::save_attempt_to_db(&root.join("attempts"), &attempt).unwrap();
    let pending = root.join("attempts/checkpoints").join(&attempt.id);
    fs::create_dir_all(&pending).unwrap();
    let orphan = root.join("attempts/checkpoints/orphan");
    fs::create_dir(&orphan).unwrap();
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(
        pending.is_dir(),
        "protect publication before the attempt records its checkpoint"
    );
    assert!(!orphan.exists());
    attempt.phase = wrq_runner::Phase::Ended;
    attempt.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
    attempt.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: attempt.id.clone(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    // Expire the attempt log before the paused job is observed.
    let expired = root.join("attempts/expired");
    fs::create_dir_all(&expired).unwrap();
    fs::write(
        expired.join(&attempt.id),
        wrq_runner::encode_attempt_record(&attempt).unwrap(),
    )
    .unwrap();
    wrq_runner::delete_attempt_from_db(&root.join("attempts"), &attempt.id).unwrap();
    fs::write(expired.join("interrupted.new"), "incomplete publication").unwrap();
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(
        attempt.tree.is_dir(),
        "an older empty reference set must keep an unobserved accepted checkpoint"
    );
    crate::runner_service::save_checkpoint_references(
        &root,
        &std::collections::BTreeSet::from([attempt.id.clone()]),
    )
    .unwrap();
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(
        attempt.tree.is_dir(),
        "a kept checkpoint must retain its input tree after log expiration"
    );
    assert!(attempt.tree.with_extension("tar.gz").is_file());
    assert!(runner
        .checkpoint_directory(attempt.checkpoint.as_ref().unwrap())
        .unwrap()
        .is_dir());
    // Replayed old snapshots cannot retire an accepted checkpoint.
    crate::runner_service::protect_attempt(&root, &attempt.id).unwrap();
    crate::runner_service::save_checkpoint_references(&root, &std::collections::BTreeSet::new())
        .unwrap();
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(attempt.tree.is_dir(), "omission is not explicit retirement");
    crate::runner_service::retire_attempts(
        &root,
        &std::collections::BTreeSet::from([attempt.id.clone()]),
    )
    .unwrap();
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(!attempt.tree.exists(), "retired input tree must be pruned");
    assert!(
        !attempt.tree.with_extension("tar.gz").exists(),
        "retired input archive must be pruned"
    );
    assert!(!root.join("attempts/checkpoints").join(&attempt.id).exists());
    drop(runner);
    let runner = wrq_runner::Runner::new(root.join("attempts"), config).unwrap();
    assert_eq!(
        runner.recover_attempt(&attempt.id).unwrap().checkpoint,
        attempt.checkpoint
    );
}
