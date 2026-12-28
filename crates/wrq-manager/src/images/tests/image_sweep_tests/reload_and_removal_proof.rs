#[test]
fn plain_reload_protects_the_new_job_image_before_first_use() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut coordinator = fixtures::basic(&root).unwrap();
    let path = root.join("host.toml");
    let config = |tag: &str| {
        format!("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[forges.forgejo]\nkind = 'forgejo'\napi_url='http://unused'\nrepositories=['o/r']\ntoken_file='/t'\njob_image='{tag}'\n")
    };
    let runner = Arc::new(Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap());
    let a = &format!(
        "localhost/wrq-build/{}:{}",
        runner.instance(),
        "a".repeat(64)
    );
    let b = "job:b";
    coordinator.local_runner = Some(Arc::clone(&runner));
    fs::write(&path, config(a)).unwrap();
    coordinator.config_path = Some(path.clone());
    coordinator.reload_config().unwrap();
    let image = |tag| {
        fake.image_with_labels(
            tag,
            &root,
            [
                ("wrq.managed".into(), "true".into()),
                ("wrq.component".into(), "job".into()),
                ("wrq.created".into(), "1".into()),
                ("wrq.image.runner".into(), runner.instance().into()),
            ]
            .into(),
        );
    };
    image(a);
    image(b);
    fs::write(&path, config(b)).unwrap();
    let reply = coordinator.handle(&Request::new("reload"), 2).unwrap();
    assert!(reply.switching_to.is_none());

    delay_call(&fake, &root, "image rm");
    thread::scope(|scope| {
        let sweep = scope.spawn(|| runner.sweep_images(172_800_000, &Arc::default()));
        wait_for(|| root.join("inventory").exists());
        fs::write(&path, config(a)).unwrap();
        let reload = coordinator.handle(&Request::new("reload"), 3);
        fs::write(root.join("release"), "").unwrap();
        sweep.join().unwrap().unwrap();
        assert!(reload
            .unwrap_err()
            .to_string()
            .contains("cannot reload configured images"));
    });
    assert_eq!(
        fake.docker(&["image", "inspect", b]).code,
        0,
        "sweep deleted B"
    );
    assert_ne!(
        fake.docker(&["image", "inspect", a]).code,
        0,
        "sweep kept A"
    );
    image(a);
    coordinator.handle(&Request::new("queue-hold"), 3).unwrap();
    let mut request = Request::new("images-apply-job-clean");
    request.engine_quiescent = true;
    let (client, server) = UnixStream::pair().unwrap();
    super::dispatch(&mut coordinator, &request, server);
    let line = BufReader::new(client).lines().last().unwrap().unwrap();
    let reply: Response = serde_json::from_str(&line).unwrap();
    assert_eq!(reply.code, 0, "{reply:?}");
    assert_eq!(reply.image_plan.unwrap().would_remove, 1);
    assert_ne!(
        fake.docker(&["image", "inspect", a]).code,
        0,
        "cleanup kept A"
    );
    assert_eq!(
        fake.docker(&["image", "rm", b]).code,
        0,
        "cleanup deleted B"
    );
}

#[test]
fn reload_cannot_name_an_image_after_a_lost_delete_reply() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runner = Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap();
    let tag = &format!(
        "localhost/wrq-build/{}:{}",
        runner.instance(),
        "a".repeat(64)
    );
    fake.image_with_labels(
        tag,
        &root,
        [
            ("wrq.managed".into(), "true".into()),
            ("wrq.component".into(), "job".into()),
            ("wrq.created".into(), "1".into()),
            ("wrq.image.runner".into(), runner.instance().into()),
        ]
        .into(),
    );
    let root_clone = root.clone();
    fake.on_call(move |_, op| {
        if op.starts_with("delete_image ") {
            let _ = fs::write(root_clone.join("delete-dispatched"), "");
            return Some(Err(std::io::Error::other("lost reply")));
        }
        None
    });
    runner.sweep_images(172_800_000, &Arc::default()).unwrap();
    fake.clear_hook();
    assert!(root.join("delete-dispatched").is_file());
    assert_eq!(fake.docker(&["image", "inspect", tag]).code, 0);
    drop(runner);

    let mut coordinator = fixtures::basic(&root).unwrap();
    let runner = Arc::new(Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap());
    coordinator.local_runner = Some(Arc::clone(&runner));
    let path = root.join("host.toml");
    let cpus = "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n";
    fs::write(&path, format!("{cpus}[forges.forgejo]\nkind = 'forgejo'\napi_url='http://unused'\nrepositories=['o/r']\ntoken_file='/t'\njob_image='{tag}'\n")).unwrap();
    coordinator.config_path = Some(path.clone());
    let reload = Request::new("reload");
    let error = coordinator.handle(&reload, 2).unwrap_err();
    assert!(error.to_string().contains("unsettled image deletion"));
    assert!(coordinator.state.ledger.config().forges.is_empty());
    assert!(!runner
        .configured_images()
        .unwrap()
        .iter()
        .any(|name| name == tag));
    fs::write(path, cpus).unwrap();
    coordinator.handle(&reload, 3).unwrap();
    assert_eq!(fake.docker(&["image", "rm", tag]).code, 0);
}

fn lose_removal_reply(fake: &MockEngine, root: &Path, reference: &str) {
    let root = root.to_path_buf();
    let target = format!("delete_image {reference}");
    fake.on_call(move |_, op| {
        if op == target && !root.join("dispatched").is_file() {
            let _ = fs::write(root.join("dispatched"), "");
            return Some(Err(std::io::Error::other("lost reply")));
        }
        None
    });
}

fn reload_coordinator(
    root: &Path,
    reference: &str,
) -> (crate::Manager<crate::SqliteStore>, Arc<Runner>) {
    let state = root.join("reload");
    fs::create_dir(&state).unwrap();
    let mut coordinator = fixtures::basic(&state).unwrap();
    let runner = Arc::new(Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap());
    coordinator.local_runner = Some(Arc::clone(&runner));
    let path = root.join("host.toml");
    fs::write(&path, format!("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[forges.forgejo]\nkind = 'forgejo'\napi_url='http://unused'\nrepositories=['o/r']\ntoken_file='/t'\njob_image='{reference}'\n")).unwrap();
    coordinator.config_path = Some(path);
    (coordinator, runner)
}

fn assert_reload_refuses_pending_removal(root: &Path, reference: &str) {
    let (mut coordinator, runner) = reload_coordinator(root, reference);
    let error = coordinator.handle(&Request::new("reload"), 2).unwrap_err();
    assert!(error.to_string().contains("unsettled image deletion"));
    assert!(coordinator.state.ledger.config().forges.is_empty());
    assert!(!runner
        .configured_images()
        .unwrap()
        .contains(&reference.into()));
}

#[test]
fn lost_reply_to_legacy_job_image_removal_blocks_reload() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runner = Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap();
    let (job, _) = crate::runner_service_tests::submitted(&root);
    fs::write(job.tree.join("compose.yml"), "services:\n  job:\n    image: job:legacy\n    build: .\n    command: ['sh', '-c', 'sleep 300']\n").unwrap();
    fs::write(job.tree.join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
    let file = wrq_core::JobFile::parse(&job.job_file).unwrap();
    let started = runner
        .start(wrq_runner::RunRequest {
            id: &job.id,
            tree: &job.tree,
            job: file.job(&job.name).unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let [id] = started.built_images.as_slice() else {
        panic!(
            "expected one legacy job image: {started:?}; calls: {:?}",
            fake.calls()
        );
    };
    lose_removal_reply(&fake, &root, id);
    assert!(runner
        .cancel(&job.id)
        .unwrap_err()
        .to_string()
        .contains("lost reply"));
    assert!(root.join("dispatched").is_file());
    assert_eq!(fake.docker(&["image", "inspect", id]).code, 0);
    drop(runner);
    assert_reload_refuses_pending_removal(&root, "job:legacy");
    assert_eq!(fake.docker(&["image", "rm", "--no-prune", id]).code, 0);
}

const PRUNE_OLD: &str = "job:old";
const PRUNE_CURRENT: &str = "wrq-job:current";

fn recorded_prune_fixture(fake: &MockEngine, root: &Path) -> String {
    Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap();
    fake.image_with_labels(
        PRUNE_OLD,
        root,
        [
            ("wrq.managed".into(), "true".into()),
            ("wrq.component".into(), "ci-image".into()),
            ("wrq.version".into(), "1.0.0".into()),
        ]
        .into(),
    );
    fake.image(PRUNE_CURRENT, root);
    let id = |tag| {
        let inspect = fake.docker(&["image", "inspect", tag]);
        assert_eq!(inspect.code, 0);
        serde_json::from_slice::<serde_json::Value>(&inspect.stdout).unwrap()[0]["Id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let old_id = id(PRUNE_OLD);
    let current_id = id(PRUNE_CURRENT);
    let versions = root.join("versions");
    fs::create_dir(&versions).unwrap();
    for (version, id) in [("1.0.0", &old_id), ("2.0.0", &current_id)] {
        let record = serde_json::json!({
            "format": 2, "expected": [PRUNE_CURRENT, "wrq-tla:1", "wrq-quint:1"],
            "version": version, "recorded_at": 1,
            "needed": {(PRUNE_CURRENT): id, "wrq-tla:1": id, "wrq-quint:1": id, "wrq-launcher": id},
        });
        fs::write(versions.join(format!("{version}.json")), record.to_string()).unwrap();
    }
    old_id
}

fn prune_recorded_fixture(root: &Path) {
    wrq_runner::prune_recorded(
        root,
        &["2.0.0".into()],
        &[PRUNE_CURRENT.into()],
        32.try_into().unwrap(),
    )
    .unwrap();
}

fn recorded_prune_lost_reply(dangling: bool) {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let old_id = recorded_prune_fixture(&fake, &root);
    if dangling {
        assert_eq!(fake.docker(&["tag", PRUNE_CURRENT, PRUNE_OLD]).code, 0);
    }
    let reference = if dangling { old_id.as_str() } else { PRUNE_OLD };
    lose_removal_reply(&fake, &root, &old_id);
    prune_recorded_fixture(&root);
    assert!(root.join("dispatched").is_file());
    assert_eq!(fake.docker(&["image", "inspect", reference]).code, 0);
    assert_reload_refuses_pending_removal(&root, reference);
    prune_recorded_fixture(&root); // An unanswered write must not be retried.
    assert_eq!(fake.docker(&["image", "inspect", reference]).code, 0);
    let marker = root.join("attempts").join(format!(
        "image-sweep-pending-{}",
        old_id.strip_prefix("sha256:").unwrap()
    ));
    // The fake has no pending writers. Model the operator clearing the reservation.
    fs::remove_file(&marker).unwrap();
    prune_recorded_fixture(&root);
    assert_ne!(fake.docker(&["image", "inspect", reference]).code, 0);
    assert!(
        !marker.exists(),
        "an acknowledged removal clears its reservation"
    );
    if dangling {
        assert_eq!(fake.docker(&["image", "rm", PRUNE_OLD]).code, 0);
    }
    assert_eq!(fake.docker(&["image", "rm", PRUNE_CURRENT]).code, 0);
}

#[test]
fn lost_reply_to_recorded_prune_id_removal_blocks_reload() {
    recorded_prune_lost_reply(true);
}

#[test]
fn lost_reply_to_recorded_prune_tag_removal_blocks_reload() {
    recorded_prune_lost_reply(false);
}

#[test]
fn recorded_prune_acknowledged_conflict_allows_reload() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let old_id = recorded_prune_fixture(&fake, &root);
    let compose = root.join("compose.yml");
    fs::write(
        &compose,
        "services: {job: {image: 'job:child', build: .}}\n",
    )
    .unwrap();
    fs::write(root.join("Dockerfile"), format!("FROM {PRUNE_OLD}\n")).unwrap();
    let file = compose.to_str().unwrap();
    assert_eq!(
        fake.docker(&[
            "compose",
            "--project-name",
            "child",
            "--file",
            file,
            "create",
            "--build",
            "job"
        ])
        .code,
        0
    );
    assert_eq!(
        fake.docker(&["compose", "--project-name", "child", "--file", file, "down"])
            .code,
        0
    );
    assert_eq!(fake.docker(&["tag", PRUNE_CURRENT, PRUNE_OLD]).code, 0);
    prune_recorded_fixture(&root);
    assert!(fake.calls().contains(&format!("delete_image {old_id}")));
    assert_eq!(fake.docker(&["image", "inspect", &old_id]).code, 0);
    let (mut coordinator, runner) = reload_coordinator(&root, &old_id);
    coordinator.handle(&Request::new("reload"), 2).unwrap();
    assert!(runner.configured_images().unwrap().contains(&old_id));
    for reference in ["job:child", old_id.as_str(), PRUNE_OLD, PRUNE_CURRENT] {
        assert_eq!(fake.docker(&["image", "rm", reference]).code, 0);
    }
}

#[test]
fn recorded_prune_podman_digest_refusal_allows_reload() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let old_id = recorded_prune_fixture(&fake, &root);
    let alias = "job:second-tag";
    // Fake Docker uses Docker's conflict wording; return Podman's reply after adding the tag.
    let old_id_clone = old_id.clone();
    let alias_clone = alias.to_owned();
    fake.on_call(move |engine, op| {
        if op == format!("delete_image {old_id_clone}") {
            assert_eq!(engine.docker(&["tag", &old_id_clone, &alias_clone]).code, 0);
            return Some(Err(std::io::Error::other(format!(
                "Error response from daemon: unable to delete image {old_id_clone} by digest with more than one tag"
            ))));
        }
        None
    });
    prune_recorded_fixture(&root);
    for reference in [PRUNE_OLD, alias] {
        assert_eq!(fake.docker(&["image", "inspect", reference]).code, 0);
    }
    let (mut coordinator, runner) = reload_coordinator(&root, PRUNE_OLD);
    coordinator.handle(&Request::new("reload"), 2).unwrap();
    assert!(runner
        .configured_images()
        .unwrap()
        .iter()
        .any(|name| name == PRUNE_OLD));
    for reference in [PRUNE_OLD, alias, PRUNE_CURRENT] {
        assert_eq!(fake.docker(&["image", "rm", reference]).code, 0);
    }
}

#[test]
fn recorded_prune_never_removes_a_tag_moved_at_dispatch() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let old_id = recorded_prune_fixture(&fake, &root);
    let old_id_clone = old_id.clone();
    fake.on_call(move |engine, op| {
        if op == format!("delete_image {PRUNE_OLD}") || op == format!("delete_image {old_id_clone}")
        {
            assert_eq!(engine.docker(&["tag", PRUNE_CURRENT, PRUNE_OLD]).code, 0);
        }
        None
    });
    prune_recorded_fixture(&root);
    assert_eq!(
        fake.docker(&["image", "inspect", PRUNE_OLD]).code,
        0,
        "the replacement tag was removed"
    );
    assert_ne!(fake.docker(&["image", "inspect", &old_id]).code, 0);
    for reference in [PRUNE_OLD, PRUNE_CURRENT] {
        assert_eq!(fake.docker(&["image", "rm", reference]).code, 0);
    }
}

#[test]
fn recorded_prune_skips_a_tag_moved_since_inventory() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let old_id = recorded_prune_fixture(&fake, &root);
    fake.on_call(|engine, op| {
        if op.starts_with("list_containers") {
            assert_eq!(engine.docker(&["tag", PRUNE_CURRENT, PRUNE_OLD]).code, 0);
        }
        None
    });
    prune_recorded_fixture(&root);
    assert!(!fake.calls().iter().any(|call| call.starts_with("image rm")));
    for reference in [old_id.as_str(), PRUNE_OLD, PRUNE_CURRENT] {
        assert_eq!(fake.docker(&["image", "rm", reference]).code, 0);
    }
}

#[test]
fn job_image_preview_is_read_only_even_while_the_queue_is_held() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    fake.image_with_labels(
        "job:old",
        root,
        [
            ("wrq.managed".into(), "true".into()),
            ("wrq.component".into(), "job".into()),
            ("wrq.created".into(), "1".into()),
        ]
        .into(),
    );
    let mut coordinator = fixtures::basic(root).unwrap();
    coordinator.local_runner = Some(Arc::new(
        Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap(),
    ));
    let mut request = Request::new("images-clean-job");
    let call = |c: &mut _, r: &Request| crate::base_prune_tests::ask(c, r).join().unwrap();
    request.verb = "images-apply-job-clean".into();
    let refusal = call(&mut coordinator, &request).error.unwrap();
    assert!(refusal.contains("queue"), "{refusal}");
    coordinator.handle(&Request::new("queue-hold"), 1).unwrap();
    assert!(call(&mut coordinator, &request)
        .error
        .unwrap()
        .contains("--engine-quiescent"));
    request.verb = "images-clean-job".into();
    let preview = call(&mut coordinator, &request).image_plan.unwrap();
    assert_eq!(preview.would_remove, 1);
    assert!(!fake.calls().iter().any(|line| line.starts_with("image rm")));

    request.verb = "images-apply-job-clean".into();
    request.engine_quiescent = true;
    let (client, server) = UnixStream::pair().unwrap();
    crate::image_sweep::dispatch(&mut coordinator, &request, server);
    assert!(coordinator
        .handle(&Request::new("queue-release"), 2)
        .unwrap_err()
        .to_string()
        .contains("during job image cleanup"));
    let lines: Vec<_> = BufReader::new(client).lines().map(Result::unwrap).collect();
    assert!(lines[0].starts_with("wrq: Would remove 1"), "{lines:?}");
    assert!(lines.iter().any(|line| line.contains("Finished batch 1/1")));
    let reply: Response = serde_json::from_str(lines.last().unwrap()).unwrap();
    assert_eq!(reply.code, 0, "{reply:?}");
    assert_eq!(reply.image_plan.unwrap().would_remove, 1);
    coordinator
        .handle(&Request::new("queue-release"), 3)
        .unwrap();
}

#[test]
fn job_image_cleanup_drains_the_current_delete_on_service_stop() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let labels: std::collections::BTreeMap<_, _> = [
        ("wrq.managed".into(), "true".into()),
        ("wrq.component".into(), "job".into()),
        ("wrq.created".into(), "1".into()),
    ]
    .into();
    fake.images((0..33).map(|i| (format!("job:{i}"), labels.clone())), &root);
    delay_call(&fake, &root, "image rm");
    let mut coordinator = fixtures::basic(&root).unwrap();
    coordinator.local_runner = Some(Arc::new(
        Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap(),
    ));
    coordinator.handle(&Request::new("queue-hold"), 1).unwrap();
    let mut request = Request::new("images-apply-job-clean");
    request.engine_quiescent = true;
    let shutdown = Arc::new(AtomicBool::new(false));
    coordinator.job_image_task.use_shutdown(&shutdown);
    let pending_upkeep = Arc::clone(&coordinator.admission_lock);
    let reply = crate::base_prune_tests::ask(&mut coordinator, &request)
        .join()
        .unwrap();
    assert!(reply.error.unwrap().contains("maintenance is dispatched"));
    drop(pending_upkeep);
    let (client, server) = UnixStream::pair().unwrap();
    super::dispatch(&mut coordinator, &request, server);
    wait_for(|| root.join("inventory").exists());
    let mut upkeep = None;
    crate::service::start_upkeep(
        &coordinator,
        coordinator.local_runner.as_ref().unwrap(),
        &mut upkeep,
        true,
        true,
        true,
    );
    assert!(upkeep.is_none(), "cannot dispatch upkeep during apply");
    shutdown.store(true, Ordering::Relaxed);
    // The coordinator has not reached its drain yet. The apply must see the service signal.
    fs::write(root.join("release"), "").unwrap();
    let line = BufReader::new(client).lines().last().unwrap().unwrap();
    let response: Response = serde_json::from_str(&line).unwrap();
    assert!(response.error.unwrap().contains("runner stop"));
    assert_eq!(response.image_plan.unwrap().would_remove, 32);
    let refused = crate::base_prune_tests::ask(&mut coordinator, &request)
        .join()
        .unwrap();
    assert!(refused.error.unwrap().contains("runner is stopping"));
    coordinator.job_image_task.stop_and_join();
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| call.starts_with("delete_image "))
            .count(),
        32
    );
    for i in 0..33 {
        let _removed = fake.docker(&["image", "rm", &format!("job:{i}")]);
    }
}

fn wait_for(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "sweep did not reach the expected point"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
}
