#[test]
fn image_sweep_removes_only_old_unclaimed_unused_prepared_images() {
    use crate::image_admission::{self, Check};
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let runner = Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap();
    let key = "a".repeat(64);
    let scoped = format!("localhost/wrq-build/{}:{key}", runner.instance());
    let used = format!(
        "localhost/wrq-build/{}:{}",
        runner.instance(),
        "b".repeat(64)
    );
    let old = format!(
        "localhost/wrq-build/{}:{}",
        runner.instance(),
        "c".repeat(64)
    );
    let young = format!(
        "localhost/wrq-build/{}:{}",
        runner.instance(),
        "d".repeat(64)
    );
    let docker = |args: &[&str]| assert_eq!(fake.docker(args).code, 0, "{args:?}");
    fs::write(root.join("Dockerfile"), "FROM scratch\n").unwrap();
    for (tag, created) in [
        (&scoped, 1),
        (&used, 2),
        (&old, 3_599_999),
        (&young, 3_600_001),
    ] {
        docker(&[
            "build",
            "--tag",
            tag,
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.component=job",
            "--label",
            &format!("wrq.created={created}"),
            "--label",
            &format!("wrq.image.runner={}", runner.instance()),
            "--",
            root.to_str().unwrap(),
        ]);
    }
    let images = wrq_runner::PreparedImages {
        keys: [("job".into(), key)].into(),
        ..Default::default()
    };
    let probe = || {
        image_admission::probe(
            &runner,
            "queued",
            images.clone(),
            &std::collections::BTreeMap::new(),
        )
        .unwrap()
        .0
    };
    let Check::Ready(mut images) = probe() else {
        panic!("expected the prepared image to be ready");
    };
    runner.claim_prepared_images("queued", &mut images).unwrap();
    assert!(images.claim.is_some());
    docker(&["create", "--name", "uses-prepared", &used, "true"]);
    runner
        .sweep_images(7_200_000, &Arc::new(AtomicBool::new(false)))
        .unwrap();
    assert!(matches!(probe(), Check::Ready(_)));
    assert_ne!(fake.docker(&["image", "inspect", &old]).code, 0);
    docker(&["rm", "uses-prepared"]);
    for tag in [&scoped, &used, &young] {
        docker(&["image", "rm", tag]);
    }
}

#[test]
fn image_task_drains_due_teardown_without_waiting_for_the_sweep_interval() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let (job, _) = crate::runner_service_tests::submitted(root);
    fs::write(
        job.tree.join("compose.yml"),
        "services: {job: {build: .}}\n",
    )
    .unwrap();
    fs::write(job.tree.join("Dockerfile"), "FROM scratch\n").unwrap();
    let config = RunnerConfig {
        image_teardown_grace_secs: 0,
        ..Default::default()
    };
    let runner = Arc::new(Runner::open(root.join("attempts"), config).unwrap());
    let file = wrq_core::JobFile::parse(&job.job_file).unwrap();
    let declared = file.job(&job.name).unwrap();
    let (images, _) = runner.resolve_images(&job.tree, declared, &job.id).unwrap();
    let key = images.keys.values().next().unwrap();
    let tag = format!("localhost/wrq-build/{}:{key}", runner.instance());
    fake.image_with_labels(
        &tag,
        &job.tree,
        [
            ("wrq.managed".into(), "true".into()),
            ("wrq.component".into(), "job".into()),
            ("wrq.image.runner".into(), runner.instance().into()),
        ]
        .into(),
    );
    let started = runner
        .start_prepared(
            wrq_runner::RunRequest {
                id: &job.id,
                tree: &job.tree,
                job: declared,
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &images,
        )
        .unwrap();
    assert_eq!(
        started.phase,
        wrq_runner::Phase::Running,
        "{:?}",
        started.outcome
    );
    runner.cancel(&job.id).unwrap();
    let other_id = "unrelated-prepared";
    fs::write(
        job.tree.join("Dockerfile"),
        "FROM scratch\nLABEL fixture=other\n",
    )
    .unwrap();
    let (other, _) = runner
        .resolve_images(&job.tree, declared, other_id)
        .unwrap();
    let other_key = other.keys.values().next().unwrap();
    assert_ne!(key, other_key);
    let other_tag = format!("localhost/wrq-build/{}:{other_key}", runner.instance());
    fake.image_with_labels(
        &other_tag,
        &job.tree,
        [
            ("wrq.managed".into(), "true".into()),
            ("wrq.component".into(), "job".into()),
            ("wrq.image.runner".into(), runner.instance().into()),
        ]
        .into(),
    );
    delay_call(&fake, root, "image rm");
    let now = UnixMillis::from_millis(u64::MAX);
    let last = UnixMillis::from_millis(u64::MAX - 1);
    let mut sweep = ImageSweep::default();
    sweep.last_sweep = Some(last);
    sweep.tick_with_root(&runner, root, now, None, None);
    wait_for(|| root.join("inventory").exists());
    let unrelated = runner
        .start_prepared(
            wrq_runner::RunRequest {
                id: other_id,
                tree: &job.tree,
                job: declared,
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &other,
        )
        .unwrap();
    assert_eq!(
        unrelated.phase,
        wrq_runner::Phase::Running,
        "{:?}",
        unrelated.outcome
    );
    assert_eq!(
        runner.cancel(other_id).unwrap().phase,
        wrq_runner::Phase::Ended
    );
    assert!(
        !root.join("call-finished").exists(),
        "unrelated start and cleanup waited for the delete"
    );
    fs::write(root.join("release"), "").unwrap();
    wait_for(|| {
        sweep
            .task
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
    });
    assert_eq!(sweep.last_sweep, Some(last));
    assert_ne!(fake.docker(&["image", "inspect", &tag]).code, 0);
    assert_eq!(fake.docker(&["image", "rm", &other_tag]).code, 0);
}

#[test]
fn image_sweep_does_not_delete_a_build_while_a_new_key_is_resolving() {
    late_build_key(false);
    late_build_key(true);
}

fn late_build_key(resolve: bool) {
    use crate::image_admission::{self, Check};
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runner = Arc::new(Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap());
    let prepared = job_and_prepared_images(&fake, &root, &runner, 7_200_000);
    let mut coordinator = fixtures::basic(&root).unwrap();
    let job = coordinator.state.jobs["job-1"].clone();
    delay_call(&fake, &root, "container ls");
    let mut sweep = ImageSweep::default();
    let now = crate::service::now();
    sweep.tick_with_root(
        &runner,
        &root,
        UnixMillis::from_millis(now),
        None,
        Some(&coordinator.image_checks),
    );
    wait_for(|| root.join("inventory").exists());
    coordinator.image_checks.track(&job, || {
        thread::spawn(|| {
            Ok((
                Check::Ready(wrq_runner::PreparedImages {
                    keys: [("job".into(), "a".repeat(64))].into(),
                    ..Default::default()
                }),
                Vec::new(),
                None,
            ))
        })
    });
    if resolve {
        wait_for(|| !coordinator.image_checks.probing());
        image_admission::refresh(
            &mut coordinator,
            |_, _, _, _| panic!("ready image needs no retry"),
            now,
        )
        .unwrap();
        assert!(coordinator.image_checks.has_prepared_images(&job.id));
    }
    fs::write(root.join("release"), "").unwrap();
    sweep.task.take().unwrap().join().unwrap();
    assert_eq!(fake.docker(&["image", "inspect", &prepared]).code, 0);
}

#[test]
fn image_sweep_does_not_overlap() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    delay_call(&fake, &root, "image ls");
    let runner = Arc::new(Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap());
    let mut sweep = ImageSweep::default();
    let at = UnixMillis::from_millis;
    sweep.tick_with_root(&runner, &root, at(100), None, None);
    wait_for(|| root.join("inventory").exists());
    sweep.tick_with_root(&runner, &root, at(600_100), None, None);
    assert_eq!(sweep.last_sweep, Some(at(100)));
    fs::write(root.join("release"), "").unwrap();
    wait_for(|| {
        sweep
            .task
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
    });
    sweep.tick_with_root(&runner, &root, at(600_099), None, None);
    assert!(sweep.task.is_none());
    sweep.tick_with_root(&runner, &root, at(600_100), None, None);
    assert_eq!(sweep.last_sweep, Some(at(600_100)));
    assert!(sweep.task.is_some());
    wait_for(|| {
        sweep
            .task
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
    });
}

const HOST: &str = "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n";
