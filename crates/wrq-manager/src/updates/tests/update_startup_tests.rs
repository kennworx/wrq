use super::ImageRecording;
use std::{
    fs,
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};
use wrq_runner::MockEngine;

#[tokio::test(start_paused = true)]
async fn image_recording_releases_handover_after_a_stuck_commit() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    crate::Startup::publish(dir.path(), "service up", None).unwrap();
    let (release, wait) = mpsc::channel::<()>();
    let recording = thread::spawn(move || {
        let _released = wait.recv();
        String::new()
    });
    let (_, progress) = mpsc::channel();
    let now = wrq_runner::clock::std_instant;
    let mut task = ImageRecording::started(dir.path(), Ok(recording), progress, now());
    let config = wrq_runner::RunnerConfig {
        image_names: vec!["wrq-job:current".into()],
        ..Default::default()
    };
    let version = crate::running_version();
    crate::image_retention::observe_version(dir.path(), &version).unwrap();
    let schedule = dir.path().join("versions/image-prune-schedule.sqlite");
    let before = fs::read(&schedule).unwrap();
    let just_before = Duration::from_millis(1);
    tokio::time::advance(super::SWITCH_WAIT - just_before).await;
    task.tick(dir.path(), &config, true, true, now());
    assert!(
        task.blocks_switch(),
        "a pending switch waits the full interval"
    );
    tokio::time::advance(just_before).await;
    task.tick(dir.path(), &config, true, false, now());
    assert!(
        task.blocks_switch(),
        "elapsed time alone must not end recording"
    );
    task.tick(dir.path(), &config, true, true, now());
    assert!(!task.blocks_switch());
    assert!(crate::Startup::read(dir.path())
        .unwrap()
        .image_recording
        .unwrap()
        .contains("timed out"));
    crate::image_retention::run_when_safe(
        dir.path(),
        &version,
        &config,
        86_400_000,
        task.retention_ready(true),
    );
    assert_eq!(
        fs::read(schedule).unwrap(),
        before,
        "switch timeout must not spend the daily pass while recording is blocked"
    );
    drop(release);
}

#[test]
fn due_upkeep_waits_for_recording_then_uses_the_configured_batch() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let names = ["wrq-job:current", "wrq-tla:1", "wrq-quint:1"].map(str::to_owned);
    fake.images(
        names.iter().cloned().map(|name| (name, Default::default())),
        &root,
    );
    let container = fake.docker(&["create", "--name", "launcher", "wrq-job:current"]);
    assert_eq!(container.code, 0);
    let container = String::from_utf8(container.stdout).unwrap();
    let id = container.trim();
    let identity = wrq_runner::LauncherIdentity::from_evidence(
        Some(id),
        Some(&format!("0::/docker/{id}")),
        None,
    );
    crate::base_prune_tests::delay_call(&fake, &root, "image ls");
    let config = wrq_runner::RunnerConfig {
        image_names: names.to_vec(),
        image_keep_versions: 1,
        image_inspect_batch: 2.try_into().unwrap(),
        ..Default::default()
    };
    let runner = Arc::new(wrq_runner::Runner::open(root.join("attempts"), config.clone()).unwrap());
    let mut coordinator = crate::fixtures::basic(&root).unwrap();
    let host = wrq_core::HostConfig::parse("[cpus]\ngeneral=[0]\ntla=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[forges.forgejo]\nkind = 'forgejo'\napi_url='http://forgejo/api/v1'\nrepositories=['o/r']\ntoken_file='/t'\njob_image='custom-job:current'\nimage='custom-forgejo:latest'\n").unwrap();
    coordinator.state.ledger.reload(host);
    coordinator.publish_image_config(Some(&mut runner.try_reload_images().unwrap()));
    let version = crate::running_version();
    crate::image_retention::observe_version(&root, &version).unwrap();
    let schedule = root.join("versions/image-prune-schedule.sqlite");
    let before = fs::read(&schedule).unwrap();
    let record = root.join(format!("versions/{version}.sqlite"));
    let (send, receive) = mpsc::channel();
    let work_root = root.clone();
    let batch = config.image_inspect_batch;
    let task = thread::Builder::new().spawn(move || {
        wrq_runner::record_images(&work_root, &version, &names, batch, Some(send), &identity)
            .unwrap();
        "finished".into()
    });
    let mut recording = ImageRecording::started(&root, task, receive, Instant::now());
    let deadline = Instant::now() + Duration::from_secs(3);
    while !root.join("inventory").exists() {
        assert!(Instant::now() < deadline, "recording did not enter Docker");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
    }
    let upkeep = |recording: &ImageRecording| {
        let mut task = None;
        crate::service::start_upkeep(
            &coordinator,
            &runner,
            &mut task,
            true,
            true,
            recording.retention_ready(true),
        );
        task.unwrap().join().unwrap().unwrap();
    };
    upkeep(&recording);
    assert_eq!(
        fs::read(&schedule).unwrap(),
        before,
        "a due pass must not consume the daily slot during recording"
    );
    assert!(!record.exists());
    fs::write(root.join("release"), "").unwrap();
    while !recording.retention_ready(true) {
        assert!(Instant::now() < deadline, "recording did not finish");
        recording.tick(&root, &config, true, false, Instant::now());
        wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
    }
    assert!(record.is_file());
    let calls = fake.calls().len();
    upkeep(&recording);
    assert_ne!(fs::read(&schedule).unwrap(), before);
    let retention_calls = fake.calls();
    for name in ["custom-job:current", "custom-forgejo:latest"] {
        assert!(retention_calls[calls..].iter().any(|call| {
            call.starts_with("inspect_image ") && call.split_whitespace().any(|arg| arg == name)
        }));
    }
    assert!(
        retention_calls[calls..]
            .iter()
            .any(|call| call == "list_images"),
        "retention must inspect recorded images"
    );
    assert_eq!(fake.docker(&["rm", "launcher"]).code, 0);
    for name in &config.image_names {
        assert_eq!(fake.docker(&["image", "rm", name]).code, 0);
    }
}

#[test]
fn github_forge_image_is_not_a_required_version_record_input() {
    let host = wrq_core::HostConfig::parse(
        "[cpus]\ngeneral=[0]\ntla=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[forges.cloud]\nkind='github'\nrepositories=['owner/repo']\ntoken_file='/unused'\njob_label='wrq-ci'\nimage='example.invalid/actions-runner:current'\nkvm_image='example.invalid/actions-kvm:1'\n",
    )
    .unwrap();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig {
            image_names: wrq_runner::RunnerConfig::image_references(&host),
            optional_image_names: wrq_runner::RunnerConfig::optional_image_references(&host),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(runner
        .config()
        .image_names
        .iter()
        .any(|name| name == "wrq-job:current"));
    let protected = runner.configured_images().unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.ledger.reload(host);
    let mut accepted = Vec::new();
    coordinator.publish_image_config(Some(&mut accepted));
    for image in [
        "example.invalid/actions-runner:current",
        "example.invalid/actions-kvm:1",
    ] {
        assert!(!runner.config().image_names.iter().any(|name| name == image));
        assert!(protected.iter().any(|name| name == image));
        assert!(accepted.iter().any(|name| name == image));
    }
}

#[test]
fn image_recording_reports_spawn_failure_without_blocking_switches() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    crate::Startup::publish(dir.path(), "service up", None).unwrap();
    let task = ImageRecording::started(
        dir.path(),
        Err(std::io::Error::other("thread limit")),
        mpsc::channel().1,
        Instant::now(),
    );
    assert!(!task.blocks_switch());
    let report = crate::Startup::read(dir.path()).unwrap();
    assert_eq!(report.step, "service up");
    assert!(report
        .image_recording
        .unwrap()
        .contains("cannot start: thread limit"));
}
