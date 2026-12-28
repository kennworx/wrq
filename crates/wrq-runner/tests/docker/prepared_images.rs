#[test]
fn image_sweep_orders_tokenless_prepared_start() {
    use std::sync::{atomic::AtomicBool, Arc};
    let fake = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("sleep 60");
    let tree = dir.path().join("tree");
    fs::write(tree.join("compose.yml"), "services: {job: {build: .}}\n").unwrap();
    fs::write(tree.join("Dockerfile"), "FROM scratch\n").unwrap();
    let (images, _) = runner.resolve_images(&tree, &job, "reuse").unwrap();
    let key = images.keys.values().next().unwrap();
    let tag = format!("localhost/wrq-build/{}:{key}", runner.instance());
    let owner = format!("wrq.image.runner={}", runner.instance());
    assert_eq!(
        fake.docker(&[
            "build",
            "--tag",
            &tag,
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.component=job",
            "--label",
            "wrq.created=1",
            "--label",
            &owner,
            "--",
            tree.to_str().unwrap()
        ])
        .code,
        0
    );
    let request = |id| RunRequest {
        id,
        tree: &tree,
        job: &job,
        cpu_ids: &[0],
        args: &[],
        project: "test",
        worktree: "/test",
        owner: None,
        tests_pool: None,
    };
    assert!(matches!(
        runner.builds.prepared_readiness(key, None).unwrap(),
        wrq_runner::BuildReadiness::Present
    ));
    let stop = Arc::new(AtomicBool::new(false));
    runner.sweep_images(3_600_001, &stop).unwrap();
    assert_eq!(
        runner
            .start_prepared(request("reuse"), &images)
            .unwrap()
            .phase,
        Phase::Running
    );
    assert_eq!(
        runner.image_claims().snapshot().unwrap().claims["reuse"].phase,
        wrq_runner::ClaimPhase::Starting
    );
    let container = runner.resources("reuse").unwrap().remove(0);
    assert_eq!(
        fake.docker(&["container", "rm", "--force", &container])
            .code,
        0
    );
    runner.sweep_images(3_600_002, &stop).unwrap();
    assert_eq!(fake.docker(&["image", "inspect", &tag]).code, 0);
    let (shared, _) = runner.resolve_images(&tree, &job, "shared").unwrap();
    assert_eq!(
        runner
            .start_prepared(request("shared"), &shared)
            .unwrap()
            .phase,
        Phase::Running
    );
    assert_eq!(runner.cancel("reuse").unwrap().phase, Phase::Ended);
    runner
        .remove_teardown_images(std::time::Instant::now() + Duration::from_secs(120), &stop)
        .unwrap();
    assert_eq!(fake.docker(&["image", "inspect", &tag]).code, 0);
    let before_cancel = std::time::Instant::now();
    assert_eq!(runner.cancel("shared").unwrap().phase, Phase::Ended);
    let after_cancel = std::time::Instant::now();
    let (stale, _) = runner.resolve_images(&tree, &job, "stale").unwrap();
    assert!(matches!(
        runner.builds.prepared_readiness(key, None).unwrap(),
        wrq_runner::BuildReadiness::Present
    ));
    assert_eq!(runner.config().image_teardown_grace_secs, 120);
    // Cancellation queues the image between these clock readings, regardless of scheduling.
    let early = before_cancel + Duration::from_secs(119);
    let due = after_cancel + Duration::from_secs(120);
    assert!(!runner.teardown_images_due(early));
    runner.remove_teardown_images(early, &stop).unwrap();
    assert_eq!(fake.docker(&["image", "inspect", &tag]).code, 0);
    fake.image("unrelated:image", &tree);
    let calls = fake.calls().len();
    assert!(runner.teardown_images_due(due));
    runner.remove_teardown_images(due, &stop).unwrap();
    let calls = &fake.calls()[calls..];
    assert!(
        calls.iter().all(|call| !call.starts_with("image ls ")),
        "teardown must not list the image inventory: {calls:?}"
    );
    assert!(calls.len() <= 5, "targeted teardown reads: {calls:?}");
    assert_ne!(fake.docker(&["image", "inspect", &tag]).code, 0);
    let before = fake
        .calls()
        .iter()
        .filter(|call| call.contains("create --no-build"))
        .count();
    let ended = runner.start_prepared(request("stale"), &stale).unwrap();
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| call.contains("create --no-build"))
            .count(),
        before
    );
    assert_eq!(ended.phase, Phase::Ended);
    assert_eq!(
        ended.outcome,
        Some(wrq_runner::Outcome::Error(
            wrq_runner::Error::StalePreparedClaim.to_string()
        ))
    );
    assert_eq!(runner.attempt("stale").unwrap().phase, Phase::Ended);
    assert!(runner.resources("stale").unwrap().is_empty());

    // Model a lost create reply before the daemon has published any container.
    fake.image_with_labels(
        &tag,
        &tree,
        [
            ("wrq.managed".into(), "true".into()),
            ("wrq.image.runner".into(), runner.instance().into()),
            ("wrq.component".into(), "job".into()),
        ]
        .into(),
    );
    fake.on_call(|_engine, op| {
        if op.starts_with("compose ") && op.contains(" create --no-build ") {
            return Some(Err(std::io::Error::other("lost-create-reply")));
        }
        None
    });
    let (images, _) = runner.resolve_images(&tree, &job, "uncertain").unwrap();
    let ended = runner
        .start_prepared(request("uncertain"), &images)
        .unwrap();
    assert_eq!(ended.phase, Phase::Ended);
    assert!(!ended.prepared_create_settled);
    assert!(runner.resources("uncertain").unwrap().is_empty());
    let attempts = dir.path().join("attempts");
    let log = attempts.join("image-builds").join(key);
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, "retained build log").unwrap();
    let mut config = runner.config().clone();
    config.build_retention_age = Duration::ZERO;
    let runner = wrq_runner::Runner::open(attempts, config).unwrap();
    runner
        .maintain_with_builds(Some(&Default::default()), &Default::default())
        .unwrap();
    assert_eq!(fake.docker(&["image", "inspect", &tag]).code, 0);
    assert!(log.exists());

    // In this fake there is no pending create. Release it to isolate the delete reservation.
    assert!(runner
        .image_claims()
        .release(
            "uncertain",
            ended.prepared_claim.as_ref().unwrap(),
            wrq_runner::ClaimPhase::Starting
        )
        .unwrap());
    let image = fake.docker(&["image", "inspect", "--format", "{{.Id}}", &tag]);
    assert_eq!(image.code, 0);
    let id = std::str::from_utf8(&image.stdout)
        .unwrap()
        .trim()
        .strip_prefix("sha256:")
        .unwrap();
    let pending = log
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(format!("image-sweep-pending-{id}"));
    fs::write(&pending, "").unwrap();
    runner
        .maintain_with_builds(Some(&Default::default()), &Default::default())
        .unwrap();
    assert_eq!(fake.docker(&["image", "inspect", &tag]).code, 0);
    assert!(log.exists());
    fs::remove_file(pending).unwrap();
    runner
        .maintain_with_builds(Some(&Default::default()), &Default::default())
        .unwrap();
    assert_ne!(fake.docker(&["image", "inspect", &tag]).code, 0);
    assert!(!log.exists());
}

#[test]
fn prepared_claim_tracks_shared_jobs_through_restart_and_cleanup() {
    let fake = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("sleep 60");
    let tree = dir.path().join("tree");
    fs::write(tree.join("compose.yml"), "services: {job: {build: .}}\n").unwrap();
    let recipe = tree.join("Dockerfile");
    fs::write(&recipe, "FROM alpine:3.20\n").unwrap();
    let (mut a, _) = runner.resolve_images(&tree, &job, "a").unwrap();
    let (mut b, _) = runner.resolve_images(&tree, &job, "b").unwrap();
    let (mut uncertain, _) = runner.resolve_images(&tree, &job, "uncertain").unwrap();
    assert_eq!(a.keys, b.keys);
    let key = a.keys.values().next().unwrap();
    let tag = format!("localhost/wrq-build/{}:{key}", runner.instance());
    fake.image(&tag, &tree);
    assert_eq!(
        runner
            .claim_prepared_images("a", &mut a)
            .unwrap_err()
            .to_string(),
        format!("cannot claim unowned prepared image {tag}")
    );
    assert_eq!(fake.docker(&["image", "rm", &tag]).code, 0);
    assert_eq!(
        fake.docker(&[
            "build",
            "--file",
            recipe.to_str().unwrap(),
            "--tag",
            &tag,
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.component=job",
            "--label",
            &format!("wrq.image.runner={}", runner.instance()),
            "--",
            tree.to_str().unwrap(),
        ])
        .code,
        0
    );
    let mut empty = wrq_runner::PreparedImages::default();
    runner.claim_prepared_images("a", &mut empty).unwrap();
    assert!(empty.claim.is_none());
    let mut invalid = a.clone();
    invalid.keys.insert("job".into(), "invalid".into());
    assert_eq!(
        runner
            .claim_prepared_images("a", &mut invalid)
            .unwrap_err()
            .to_string(),
        "invalid prepared image key"
    );
    runner.claim_prepared_images("a", &mut a).unwrap();
    runner.claim_prepared_images("b", &mut b).unwrap();
    runner
        .claim_prepared_images("uncertain", &mut uncertain)
        .unwrap();
    let stale = a.clone();
    runner.claim_prepared_images("a", &mut a).unwrap();
    let a: wrq_runner::PreparedImages =
        serde_json::from_value(serde_json::to_value(a).unwrap()).unwrap();
    let request = |id| RunRequest {
        id,
        tree: &tree,
        job: &job,
        cpu_ids: &[0],
        args: &[],
        project: "test",
        worktree: "/test",
        owner: None,
        tests_pool: None,
    };
    assert!(runner.claim_prepared_project("a", &a).unwrap());
    fs::create_dir(runner.directory("a")).unwrap();
    let _ = runner.start_prepared(request("a"), &a).unwrap_err();
    assert_eq!(
        runner.image_claims().snapshot().unwrap().claims["a"].phase,
        wrq_runner::ClaimPhase::Ready
    );
    fs::remove_dir(runner.directory("a")).unwrap();
    let mut empty_keys = a.clone();
    empty_keys.keys.clear();
    assert_eq!(
        runner
            .start_prepared(request("a"), &empty_keys)
            .unwrap_err()
            .to_string(),
        "prepared image claim has no build keys"
    );
    assert!(runner.resources("a").unwrap().is_empty());
    assert!(!runner.directory("a").exists());
    assert_eq!(
        runner
            .start_prepared(request("a"), &stale)
            .unwrap_err()
            .to_string(),
        "prepared image claim is stale"
    );
    assert!(runner.resources("a").unwrap().is_empty());
    for (id, images) in [("a", &a), ("b", &b), ("uncertain", &uncertain)] {
        assert!(runner.claim_prepared_project(id, images).unwrap());
        assert_eq!(
            runner.start_prepared(request(id), images).unwrap().phase,
            Phase::Running
        );
    }
    let owned = runner.image_claims().snapshot().unwrap();
    assert_eq!(owned.claims["a"].phase, wrq_runner::ClaimPhase::Starting);
    assert_eq!(owned.claims["a"].images, owned.claims["b"].images);
    let container = runner.resources("a").unwrap().remove(0);
    assert_eq!(
        fake.docker(&["container", "rm", "--force", &container])
            .code,
        0
    );
    let mut saved = runner.attempt("uncertain").unwrap();
    saved.prepared_create_settled = false;
    runner.save_attempt(&saved).unwrap();
    let container = runner.resources("uncertain").unwrap().remove(0);
    assert_eq!(
        fake.docker(&["container", "rm", "--force", &container])
            .code,
        0
    );
    let restarted = Runner::new(dir.path().join("attempts"), runner.config().clone()).unwrap();
    let claims = restarted.image_claims().snapshot().unwrap();
    assert_eq!(
        claims.claims["uncertain"].phase,
        wrq_runner::ClaimPhase::Starting
    );
    assert!(restarted.attempt("uncertain").unwrap().cleaned);
    assert_eq!(claims.claims["a"].phase, wrq_runner::ClaimPhase::Released);
    assert_eq!(claims.claims["b"].phase, wrq_runner::ClaimPhase::Starting);
    assert_eq!(cancel_patiently(&restarted, "b").phase, Phase::Ended);
    assert_eq!(fake.docker(&["image", "rm", &tag]).code, 0);
}
