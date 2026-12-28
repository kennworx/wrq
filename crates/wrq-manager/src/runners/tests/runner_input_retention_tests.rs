//! A runner drops its own copy of an ended attempt's input at the next pass, as the coordinator
//! does (after ).
use std::{collections::BTreeSet, fs, path::PathBuf};
use wrq_runner::{Attempt, Checkpoint, Outcome, Phase, Recovery, Runner, RunnerConfig};

fn runner(root: &std::path::Path) -> Runner {
    let config = RunnerConfig {
        host: format!("input-{}", root.file_name().unwrap().to_string_lossy()),
        ..Default::default()
    };
    Runner::new(root.join("attempts"), config).unwrap()
}

/// A shared input tree with its archive under `root/archives`.
fn input(root: &std::path::Path, name: &str) -> PathBuf {
    let tree = root.join("archives").join(name);
    fs::create_dir_all(&tree).unwrap();
    fs::write(tree.with_extension("tar.gz"), "input").unwrap();
    crate::input_retention_tests::age_archive(&tree);
    tree
}

fn present(tree: &std::path::Path) -> bool {
    tree.is_dir() && tree.with_extension("tar.gz").is_file()
}

/// Record attempt `id` on the runner, reading `tree`, in `phase` with `outcome`.
fn record(
    runner: &Runner,
    id: &str,
    tree: &std::path::Path,
    phase: Phase,
    outcome: Option<Outcome>,
) -> Attempt {
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = id.into();
    attempt.tree = tree.into();
    attempt.phase = phase;
    attempt.outcome = outcome;
    attempt.cleaned = true;
    fs::create_dir_all(runner.directory(id)).unwrap();
    let attempts = runner.directory(id).parent().unwrap().to_path_buf();
    wrq_runner::save_attempt_to_db(&attempts, &attempt).unwrap();
    attempt
}

fn with_checkpoint(runner: &Runner, attempt: &mut Attempt) {
    attempt.checkpoint = Some(Checkpoint {
        attempt: attempt.id.clone(),
        recovery: Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    let attempts = runner
        .directory(&attempt.id)
        .parent()
        .unwrap()
        .to_path_buf();
    wrq_runner::save_attempt_to_db(&attempts, attempt).unwrap();
}

fn pass(root: &std::path::Path, runner: &Runner) {
    crate::runner_service::retain_archives(root, runner).unwrap();
}

#[test]
fn an_ended_attempts_input_is_gone_at_the_next_pass_though_its_record_stays() {
    let _engine = wrq_runner::MockEngine::install();
    let directory = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(directory.path()).unwrap();
    let runner = runner(&root);
    let tree = input(&root, "input");
    record(&runner, "job-1", &tree, Phase::Running, None);
    pass(&root, &runner);
    assert!(present(&tree), "a running attempt reads its input");
    record(&runner, "job-1", &tree, Phase::Ended, Some(Outcome::Passed));
    pass(&root, &runner);
    assert!(!tree.exists(), "the input outlived its attempt");
    assert!(!tree.with_extension("tar.gz").exists());
    assert!(runner.has_attempt("job-1").unwrap());
}

#[test]
fn a_paused_attempt_keeps_its_input_until_the_coordinator_releases_it() {
    let _engine = wrq_runner::MockEngine::install();
    let directory = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(directory.path()).unwrap();
    let runner = runner(&root);
    let tree = input(&root, "input");
    let paused = Some(Outcome::Paused("at cap".into()));
    let mut attempt = record(&runner, "job-1", &tree, Phase::Ended, paused);
    with_checkpoint(&runner, &mut attempt);
    crate::runner_service::protect_attempt(&root, "job-1").unwrap();
    crate::runner_service::save_checkpoint_references(&root, &BTreeSet::from(["job-1".into()]))
        .unwrap();
    pass(&root, &runner);
    assert!(present(&tree), "a paused job resumes from its input");
    // `wrq cancel` of the paused job: the coordinator names no checkpoint and retires the attempt.
    crate::runner_service::save_checkpoint_references(&root, &BTreeSet::new()).unwrap();
    crate::runner_service::retire_attempts(&root, &BTreeSet::from(["job-1".into()])).unwrap();
    pass(&root, &runner);
    assert!(!tree.exists(), "cancelling a paused job ends it");
    assert!(!tree.with_extension("tar.gz").exists());
}

#[test]
fn attempts_sharing_one_tree_keep_it_until_the_last_has_ended() {
    let _engine = wrq_runner::MockEngine::install();
    let directory = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(directory.path()).unwrap();
    let runner = runner(&root);
    let tree = input(&root, "input");
    record(&runner, "job-1", &tree, Phase::Ended, Some(Outcome::Passed));
    record(&runner, "job-2", &tree, Phase::Running, None);
    pass(&root, &runner);
    assert!(present(&tree), "job-2 has not ended");
    record(
        &runner,
        "job-2",
        &tree,
        Phase::Ended,
        Some(Outcome::Failed(1)),
    );
    pass(&root, &runner);
    assert!(!tree.exists());
    assert!(!tree.with_extension("tar.gz").exists());
}
