#[test]
fn image_sweep_removes_a_dangling_ci_derivative_but_keeps_the_configured_base() {
    let f = Fixture::new();
    let base = f.image("ci:base", "ci-image", "100");
    *f.runner.try_reload_images().unwrap() = vec!["ci:base".into()];
    fs::write(f.dir.path().join("Dockerfile"), "FROM ci:base\n").unwrap();
    // The fake's standalone build does not inherit labels.
    f.image("ci:derivative", "ci-image", "100");
    let stale = f.fake.untagged_image("ci:derivative", &[]);
    f.record_built(&[&stale]);
    // The foreign image has the same inherited labels (including wrq.image.job).
    f.image("foreign:derivative", "ci-image", "100");
    let foreign = f.fake.untagged_image("foreign:derivative", &[]);
    let stop = Arc::default();
    let preview = f
        .runner
        .preview_job_images(NOW, None, &stop, f.runner.configured_sweep_ages())
        .unwrap();
    assert_eq!(preview.would_remove, 0);
    assert!(preview
        .text
        .contains("3: base, alias, pinned or configured image"));
    assert!(crate::docker::Local
        .dangling_images()
        .unwrap()
        .contains(&stale));
    let start = std::time::Instant::now();
    f.runner.sweep_images(NOW, &Arc::default()).unwrap();
    eprintln!("inherited-label fake sweep: {:?}", start.elapsed());
    assert!(
        !f.exists(&stale),
        "inherited CI label still pins a dangling image"
    );
    assert!(f.exists(&base));
    let report = f.runner.image_report().unwrap();
    assert!(
        !f.exists(&foreign),
        "aged dangling wrq-managed images are swept instead of leaking"
    );
    assert_eq!((report.removed, report.dangling), (2, Some(0)));
    assert_eq!(report.kept["configured or current image"], 1);
    f.docker(&["image", "rm", &base]);
}

#[test]
fn image_sweep_resolves_all_dangling_provenance_before_removal() {
    let f = Fixture::new();
    let ids = [f.dangling_job("job:one"), f.dangling_job("job:two")];
    let attempts = f.runner.directory("j").parent().unwrap().to_path_buf();
    f.fake.on_call(move |_, op| {
        if op.starts_with("delete_image ") {
            let _ = crate::attempt_db::delete_attempt_from_db(&attempts, "j");
        }
        None
    });
    // An attempt record can be pruned mid-pass. That must not require a read
    // during the timed phase, or invalidate the immutable IDs already observed.
    f.runner.sweep_images(NOW, &Arc::default()).unwrap();
    assert_eq!(f.runner.image_report().unwrap().removed, 2);
    assert!(ids.iter().all(|id| !f.exists(id)));
}

#[test]
fn image_sweep_rotates_past_permanently_refused_prefix() {
    let f = Fixture::new();
    f.fake.images(
        (0..129).map(|n| {
            (
                crate::image_build::shared_image(f.runner.instance(), &format!("{n:064x}")),
                [
                    ("wrq.managed".into(), "true".into()),
                    ("wrq.component".into(), "job".into()),
                    ("wrq.image.runner".into(), f.runner.instance().into()),
                    ("wrq.created".into(), "100".into()),
                ]
                .into(),
            )
        }),
        f.dir.path(),
    );
    let mut ids: Vec<_> = crate::docker::Local
        .list_images()
        .unwrap()
        .into_iter()
        .map(|image| image.id)
        .collect();
    ids.sort_unstable();
    let tail = ids.pop().unwrap();
    let attempts = f.dir.path().join("attempts.log");
    let attempts_clone = attempts.clone();
    let tail_clone = tail.clone();
    f.fake.on_call(move |_, op| {
        if let Some(target) = op.strip_prefix("delete_image ") {
            use std::io::Write as _;
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&attempts_clone)
                .unwrap();
            writeln!(file, "{target}").unwrap();
            if target != tail_clone {
                return Some(Err(std::io::Error::other(
                    "conflict: image has dependent child images",
                )));
            }
        }
        None
    });
    let start = std::time::Instant::now();
    f.runner.sweep_images(NOW, &Arc::default()).unwrap();
    eprintln!(
        "129-image refused-prefix fake sweep, first pass: {:?}",
        start.elapsed()
    );
    assert!(f.exists(&tail), "the first pass went past the 128 attempts");
    assert_eq!(fs::read_to_string(&attempts).unwrap().lines().count(), 128);
    // Keep the same inventory and one refused ID at the wrap point, but avoid
    // dispatching another 127 redundant engine removals in the second pass.
    let claims = f.runner.image_claims();
    let token = claims
        .ready("prefix", || {
            Ok(ids[1..].iter().map(|id| (id.clone(), id.clone())).collect())
        })
        .unwrap();
    let start = std::time::Instant::now();
    f.runner.sweep_images(NOW + 1, &Arc::default()).unwrap();
    eprintln!(
        "129-image refused-prefix fake sweep, second pass: {:?}",
        start.elapsed()
    );
    assert!(
        !f.exists(&tail),
        "refusals starved the tail of the next pass"
    );
    let log = fs::read_to_string(attempts).unwrap();
    assert_eq!(log.lines().nth(128), Some(tail.as_str()));
    assert_eq!(
        log.lines().nth(129),
        ids.first().map(String::as_str),
        "pass did not wrap"
    );
    assert_eq!(log.lines().count(), 130);
    assert!(claims
        .release("prefix", &token, crate::image_claims::ClaimPhase::Ready)
        .unwrap());
}

#[test]
fn image_sweep_documents_the_direct_writer_window_after_the_final_inspect() {
    let f = Fixture::new();
    let stale = f.dangling_job("job:old");
    let stale_clone = stale.clone();
    f.fake.on_call(move |engine, op| {
        if op == format!("delete_image {stale_clone}") {
            assert_eq!(
                engine
                    .docker(&["tag", &stale_clone, "external:sole-tag"])
                    .code,
                0
            );
        }
        None
    });
    f.runner.sweep_images(NOW, &Arc::default()).unwrap();
    assert!(
        !f.exists(&stale),
        "the engine permits non-forced removal after a direct writer attaches the only tag"
    );
    assert!(!f.exists("external:sole-tag"));
}

#[test]
fn image_sweep_rechecks_tags_under_the_reservation() {
    let f = Fixture::new();
    let stale = f.dangling_job("job:old");
    let stale_clone = stale.clone();
    f.fake.on_call(move |engine, op| {
        if op == format!("inspect_image {stale_clone}") {
            assert_eq!(engine.docker(&["tag", &stale_clone, "tenant:keep"]).code, 0);
        }
        None
    });
    f.runner.sweep_images(NOW, &Arc::default()).unwrap();
    assert!(f.exists("tenant:keep"));
    assert!(!f
        .fake
        .calls()
        .iter()
        .any(|call| call.starts_with("delete_image")));
    f.docker(&["image", "rm", &stale]);
}

#[test]
fn image_sweep_allows_unrelated_image_preparation_during_delete() {
    let f = Fixture::new();
    let stale = f.dangling_job("job:old");
    let base = f.image("wrq-job:current", "job-base-image", "100");
    let request = crate::job_image::JobImage {
        dockerfile: f.dir.path().join("Dockerfile"),
        configured: None,
        lock_path: f.runner.builds.alias_lock_path(),
        claims: f.runner.image_claims(),
        options: Vec::new(),
    };
    fs::write(&request.dockerfile, "FROM wrq-job:current\n").unwrap();
    let dispatched = f.dir.path().join("dispatched");
    let release = f.dir.path().join("release");
    let stale_clone = stale.clone();
    let dispatched_clone = dispatched.clone();
    let release_clone = release.clone();
    f.fake.on_call(move |_, op| {
        if op == format!("delete_image {stale_clone}") {
            let _ = fs::write(&dispatched_clone, "");
            for _ in 0..150 {
                if release_clone.exists() {
                    break;
                }
                crate::clock::sleep_blocking(std::time::Duration::from_millis(20));
            }
        }
        None
    });
    std::thread::scope(|scope| {
        let sweep = scope.spawn(|| f.runner.sweep_images(NOW, &Arc::default()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !dispatched.exists() {
            assert!(std::time::Instant::now() < deadline);
            crate::clock::sleep_blocking(std::time::Duration::from_millis(10));
        }
        let prepared = request.check(|_| Ok(()));
        let delete_still_pending = f.exists(&stale);
        fs::write(&release, "").unwrap();
        prepared.unwrap();
        sweep.join().unwrap().unwrap();
        assert!(
            delete_still_pending,
            "preparation waited for unrelated deletion"
        );
    });
    assert!(!f.exists(&stale));
    f.docker(&["image", "rm", &base]);
}

#[test]
fn image_sweep_keeps_a_foreign_tagged_derivative_with_inherited_job_labels() {
    let f = Fixture::new();
    for tag in ["other-project:current", "other-project:old"] {
        let foreign = f.image(tag, "job", "100");
        f.runner.sweep_images(NOW, &Arc::default()).unwrap();
        assert!(f.exists(&foreign), "inherited labels are not tag ownership");
        f.docker(&["image", "rm", &foreign]);
    }
}

// r[verify cluster.image-sweep]
#[test]
fn image_sweep_preserves_recent_used_claimed_and_protected_images() {
    let f = Fixture::new();
    let old = f.dangling_job("job:old");
    let invalid_age = f.image("job:invalid", "job", "invalid");
    let extra_tag = f.image("job:extra", "job", "100");
    f.reassign_tag("custom:alias", &extra_tag);
    let foreign = f.image("localhost/wrq-build/other:old", "job", "100");
    let runner_tag = f.image("wrq-runner:latest", "job", "100");
    let recent = f.image("job:recent", "job", "7000000");
    let edge = f.image("job:edge", "job", "3600000");
    let used = f.image("job:used", "job", "100");
    f.docker(&["create", "--name", "uses-job", "job:used", "true"]);
    let claimed = f.image("job:claimed", "job", "100");
    let claims = f.runner.image_claims();
    let token = claims
        .ready("queued", || Ok([("key".into(), claimed.clone())].into()))
        .unwrap();
    let dangling = f.image("temp:tag", "test", "7000000");
    f.reassign_tag("temp:tag", &recent);
    let unlabelled = f.image("unlabelled:tag", "", "100");
    f.reassign_tag("unlabelled:tag", &recent);
    let base = f.image("base:v1", "job-base-image", "100");
    f.reassign_tag("base:v1", &recent);
    let alias = f.image("example:current", "job", "100");
    let engine = f.image("wrq-tla:pinned", "job", "100");
    let model_check = f.image(
        "ghcr.io/martynovs/wrq-model-check:pinned",
        "model-check-image",
        "100",
    );
    let pinned = f.image("renamed:pinned", "ci-image", "100");
    f.reassign_tag("renamed:pinned", &recent);
    f.reassign_tag("job:claimed", &recent);
    f.reassign_tag("job:used", &recent);
    f.record_built(&[&dangling, &base, &pinned, &claimed, &used]);
    assert!(crate::docker::Local
        .dangling_images()
        .unwrap()
        .contains(&unlabelled));

    let stop = Arc::new(AtomicBool::new(false));
    let preview = f
        .runner
        .preview_job_images(NOW, None, &stop, f.runner.configured_sweep_ages())
        .unwrap();
    assert_eq!(preview.would_remove, 2);
    assert!(preview.text.contains("1: claimed or reserved"));
    f.runner.sweep_images(NOW, &stop).unwrap();
    assert!(!f.exists(&old));
    assert!(!f.exists(&dangling));
    assert!(!f.exists(&base));
    assert!(!f.exists(&pinned));
    let report = f.runner.image_report().unwrap();
    assert_eq!(report.kept["claimed, reserved or busy"], 1);
    // Keep both the container's actual ID and the ID now behind its configured name.
    assert_eq!(report.kept["used by a container"], 2);
    for id in [
        &recent,
        &edge,
        &used,
        &claimed,
        &unlabelled,
        &alias,
        &engine,
        &model_check,
    ] {
        assert!(f.exists(id), "lost {id}");
    }
    f.docker(&["rm", "uses-job"]);
    for id in [&foreign, &runner_tag] {
        assert!(f.exists(id));
        f.docker(&["image", "rm", id]);
    }
    assert!(claims
        .release("queued", &token, crate::image_claims::ClaimPhase::Ready)
        .unwrap());
    for id in [&invalid_age, &extra_tag] {
        assert!(f.exists(id));
    }
    for tag in [
        "temp:tag",
        "unlabelled:tag",
        "base:v1",
        "renamed:pinned",
        "custom:alias",
        "job:claimed",
        "job:used",
    ] {
        f.docker(&["image", "rm", tag]);
    }
    for id in [
        &recent,
        &edge,
        &used,
        &claimed,
        &unlabelled,
        &alias,
        &engine,
        &model_check,
    ] {
        f.docker(&["image", "rm", id]);
    }
    for id in [&invalid_age, &extra_tag] {
        f.docker(&["image", "rm", id]);
    }
}
