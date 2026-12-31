use crate::project_name::short;
use std::collections::BTreeSet;

const JOB: &str = "0ba85a579dedd2a7a5e36538178aeac2a8f0e5a2f6866a76e487f66070338a76";

fn name(id: &str, taken: &[&str]) -> String {
    let taken: BTreeSet<&str> = taken.iter().copied().collect();
    short(id, |name| Ok(taken.contains(name))).unwrap()
}

#[test]
fn a_first_attempt_is_named_by_the_first_eight_characters_of_its_id() {
    assert_eq!(name(JOB, &[]), "wrq-0ba85a57");
}

#[test]
fn a_later_attempt_keeps_its_number() {
    assert_eq!(name(&format!("{JOB}-2"), &[]), "wrq-0ba85a57-2");
}

#[test]
fn a_short_id_is_used_whole() {
    assert_eq!(name("j", &[]), "wrq-j");
    assert_eq!(name("j-1", &[]), "wrq-j-1");
    assert_eq!(name("01234567", &[]), "wrq-01234567");
}

#[test]
fn a_taken_prefix_grows_until_it_is_free() {
    let id = "0ba85a57ffffx";
    assert_eq!(name(id, &["wrq-0ba85a57"]), "wrq-0ba85a57f");
    let taken = ["wrq-0ba85a57", "wrq-0ba85a57f", "wrq-0ba85a57ff"];
    assert_eq!(name(id, &taken), "wrq-0ba85a57fff");
    // The attempt number follows the longer prefix.
    assert_eq!(
        name("0ba85a57ffffx-1", &["wrq-0ba85a57-1"]),
        "wrq-0ba85a57f-1"
    );
}

// r[verify jobs.project-name]
#[test]
fn two_ids_sharing_eight_characters_get_different_names() {
    let first = format!("0ba85a57{}", "1".repeat(56));
    let second = format!("0ba85a57{}", "2".repeat(56));
    let a = name(&first, &[]);
    let b = name(&second, &[a.as_str()]);
    assert_eq!((a.as_str(), b.as_str()), ("wrq-0ba85a57", "wrq-0ba85a572"));
}

#[test]
fn an_id_whose_every_prefix_is_taken_gets_a_number() {
    assert_eq!(name("job-1", &["wrq-job-1"]), "wrq-job-1_2");
    assert_eq!(name("job-1", &["wrq-job-1", "wrq-job-1_2"]), "wrq-job-1_3");
    assert_eq!(name("01234567", &["wrq-01234567"]), "wrq-01234567_2");
}

#[test]
fn a_fault_while_asking_is_the_callers() {
    let error = short("job", |_| Err(crate::Error::Docker("daemon down".into())));
    assert_eq!(error.unwrap_err().to_string(), "daemon down");
}

#[test]
fn image_resolution_skips_a_project_name_owned_by_another_job() {
    use crate::engine::container_engine::ContainerEngine as _;
    let engine = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let runner = runner_in(&root);
    engine
        .create_volume(
            "wrq-0ba85a57",
            &std::collections::BTreeMap::new(),
            std::time::Duration::from_secs(1),
        )
        .unwrap();
    std::fs::write(
        root.path().join("compose.yml"),
        "services:\n  job:\n    build: .\n",
    )
    .unwrap();
    std::fs::write(root.path().join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.sample]\nkind='container'\ncpus=1\nmemory='32MiB'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'\n").unwrap();
    let (images, _) = runner
        .resolve_images(root.path(), file.job("sample").unwrap(), JOB)
        .unwrap();
    assert_eq!(images.project, "wrq-0ba85a579");
}

#[test]
fn preparation_docker_timeout_retries_project_volume_inspect() {
    preparation_volume_timeout("inspect", false);
}

#[test]
fn preparation_docker_timeout_names_project_volume_inspect_after_two_calls() {
    preparation_volume_timeout("inspect", true);
}

#[test]
fn preparation_docker_timeout_retries_project_volume_create() {
    preparation_volume_timeout("create", false);
}

#[test]
fn preparation_docker_timeout_names_project_volume_create_after_two_calls() {
    preparation_volume_timeout("create", true);
}

#[test]
fn preparation_docker_timeout_is_saved_without_user_labels_or_paths() {
    let engine = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_in(&root);
    std::fs::write(
        root.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    volumes: ['cache:/cache']\nvolumes:\n  cache: {external: true, name: private-cache}\n",
    ).unwrap();
    let file = wrq_core::JobFile::parse("[jobs.sample]\nkind='container'\ncpus=1\nmemory='32MiB'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'\nvolumes=['cache']\n").unwrap();
    engine.fail_op_with_timeout("volume create wrq-vol-example-cache", 2);
    let attempt = runner
        .start(crate::RunRequest {
            id: JOB,
            tree: root.path(),
            job: file.job("sample").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "example",
            worktree: "/private/worktree",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    assert_eq!(attempt.phase, crate::Phase::Ended);
    assert!(
        matches!(runner.attempt(JOB).unwrap().outcome, Some(crate::Outcome::Error(message)) if message == "docker volume create: still running after 300ms"),
        "{:?}",
        runner.attempt(JOB).unwrap().outcome
    );
    assert_eq!(
        engine
            .calls()
            .iter()
            .filter(|c| c.as_str() == "volume create wrq-vol-example-cache")
            .count(),
        2
    );
    assert_eq!(
        crate::runner::take_phase_events()
            .iter()
            .filter(|(id, name, _)| id == JOB && *name == "docker_prepare_retry")
            .count(),
        1
    );
}

fn preparation_volume_timeout(action: &str, twice: bool) {
    let engine = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_in(&root);
    std::fs::write(
        root.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.sample]\nkind='container'\ncpus=1\nmemory='32MiB'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'\n").unwrap();
    let op = format!("volume {action} wrq-0ba85a57");
    engine.fail_op_with_timeout(&op, usize::from(twice) + 1);
    // Exercise the read-only probe and the separate inspect inside a real volume claim.
    let result = if action == "inspect" && !twice {
        runner
            .resolve_images(root.path(), file.job("sample").unwrap(), JOB)
            .map(|(images, _)| images.project)
    } else {
        runner.project_name(JOB)
    };
    if twice {
        assert_eq!(
            result.unwrap_err().to_string(),
            format!("docker volume {action} wrq-0ba85a57: still running after 300ms")
        );
    } else {
        assert_eq!(result.unwrap(), "wrq-0ba85a57");
    }
    assert_eq!(
        engine.calls().iter().filter(|c| c.as_str() == op).count(),
        2
    );
    assert_eq!(
        crate::runner::take_phase_events()
            .iter()
            .filter(|(id, name, _)| id == JOB && *name == "docker_prepare_retry")
            .count(),
        1
    );
}

fn runner_in(root: &tempfile::TempDir) -> crate::Runner {
    crate::Runner {
        start_clock: ("fixture".into(), std::time::Instant::now()),
        builds: crate::Builds::new(root.path(), "0123456789abcdef", 512),
        root: root.path().into(),
        config: crate::RunnerConfig::default(),
        instance: "0123456789abcdef".into(),
        oom: crate::oom::Observer::new(None),
        sampled: crate::stats::Sampled::default(),
        waiters: crate::waiters::Waiters::default(),
        container_api_proxies: Default::default(),
        device_writes: None,
        teardown_images: Default::default(),
        configured_images: Default::default(),
        image_report: Default::default(),
        image_sweep_after: Default::default(),
        remote_sweep_keys: Default::default(),
        remote_sweep_keys_at: Default::default(),
        image_use_coverage: None,
        state_volume: std::sync::Mutex::default(),
        symlink_faults: Default::default(),
        quota_removals: crate::job_cpu_quota::Removals::default(),
        cleaning_attempts: std::sync::Mutex::default(),
        attempt_locks: crate::identity_locks::IdentityLocks::default(),
        volume_locks: crate::identity_locks::IdentityLocks::default(),
        attempt_stores: std::sync::Mutex::new(None),
        scratch: None,
        job_logs: crate::job_logs::JobLogs::default(),
    }
}

// r[verify jobs.project-name]
#[test]
fn a_saved_attempt_keeps_its_name_and_takes_no_other() {
    let root = tempfile::tempdir().unwrap();
    let runner = runner_in(&root);
    let mut attempt = crate::retention_tests::attempt();
    attempt.project_name = "wrq-j".into();
    std::fs::create_dir(runner.directory("j")).unwrap();
    runner.save(&attempt).unwrap();
    let name = runner.project_name_with("j", |_| panic!("asked Docker"));
    assert_eq!(name.unwrap(), "wrq-j");
}

#[test]
fn an_unsaved_attempt_takes_the_first_free_name() {
    let root = tempfile::tempdir().unwrap();
    let runner = runner_in(&root);
    let id = format!("0ba85a57{}", "2".repeat(56));
    let mut asked = Vec::new();
    let name = runner.project_name_with(&id, |name| {
        asked.push(name.to_owned());
        Ok(name == "wrq-0ba85a57")
    });
    assert_eq!(name.unwrap(), "wrq-0ba85a572");
    assert_eq!(asked, ["wrq-0ba85a57", "wrq-0ba85a572"]);
}
