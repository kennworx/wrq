#[test]
fn image_use_pruning_is_bounded_and_does_not_authorize_deletion() {
    use crate::image_uses::{Scope, UseSite};
    let f = Fixture::new();
    let fresh = (48 * 60 * 60 * 1000_u64).to_string();
    let dangling = f.image("receipt:new", "job", &fresh);
    assert_eq!(f.fake.untagged_image("receipt:new", &[]), dangling);
    let recent = (1..=128).map(|i| (format!("sha256:{i:064x}"), "recent:1".into()));
    let gone = (129..=258).map(|i| (format!("sha256:{i:064x}"), "gone:1".into()));
    UseSite {
        root: &f.runner.root,
        project: "project",
        job: "finished",
        scope: Scope::Build {
            key: "build",
            generation: 1,
        },
    }
    .built(
        recent
            .chain(gone)
            .chain([(dangling.clone(), "receipt:new".into())])
            .collect(),
    );
    let db = rusqlite::Connection::open(f.runner.root.join("image-uses.sqlite")).unwrap();
    db.execute(
        "UPDATE image_uses SET first_ms=1, last_ms=1 WHERE tag!='recent:1'",
        [],
    )
    .unwrap();
    let count = || {
        db.query_row("SELECT count(*) FROM image_uses", [], |row| {
            row.get::<_, u32>(0)
        })
        .unwrap()
    };
    let now = 48 * 60 * 60 * 1000;
    assert!(f
        .runner
        .sweep_images(now, &Arc::new(AtomicBool::new(true)))
        .is_err());
    assert_eq!(count(), 259, "cancelled inventory must not prune");
    for expected in [259, 131, 129] {
        f.runner.sweep_images(now, &Arc::default()).unwrap();
        assert_eq!(
            count(),
            expected,
            "prune at most 128 rows per pass and keep engine-present rows"
        );
        assert!(
            f.exists(&dangling),
            "C2a cannot authorize deletion by receipt"
        );
        assert_eq!(
            f.runner.image_report().unwrap().kept["unverified provenance"],
            1
        );
    }
    f.runner
        .sweep_images(crate::runner::now() + now, &Arc::default())
        .unwrap();
    assert_eq!(
        count(),
        1,
        "the cursor wraps back to rows that later age out"
    );
    assert!(!f.exists(&dangling));
}

#[test]
fn image_use_pruning_does_not_change_the_sweep_on_database_error() {
    let f = Fixture::new();
    let old = f.dangling_job("legacy:old");
    let broken = f.runner.root.join("image-uses.sqlite");
    fs::write(&broken, "not a SQLite database").unwrap();
    f.runner
        .sweep_images(48 * 60 * 60 * 1000, &Arc::default())
        .unwrap();
    assert!(!f.exists(&old), "legacy eligibility is unchanged");
    assert_eq!(f.runner.image_report().unwrap().removed, 1);
    assert_eq!(fs::read_to_string(broken).unwrap(), "not a SQLite database");
}

#[test]
fn teardown_removal_keeps_protected_ids_and_reserves_failed_deletes() {
    let f = Fixture::new();
    let tag = "localhost/fixture:prepared";
    let retry = "localhost/fixture:retry";
    f.fake.images(
        [tag, retry].into_iter().map(|tag| {
            (
                tag.to_owned(),
                [
                    ("wrq.managed".into(), "true".into()),
                    ("wrq.component".into(), "job".into()),
                    ("wrq.image.runner".into(), f.runner.instance().into()),
                ]
                .into(),
            )
        }),
        f.dir.path(),
    );
    let id = f.docker(&["image", "inspect", "--format", "{{.Id}}", tag]);
    let retried = f.docker(&["image", "inspect", "--format", "{{.Id}}", retry]);
    let protected = f.image("wrq-job:current", "job", "1");
    *f.runner.try_reload_images().unwrap() = vec!["wrq-job:current".into()];
    let release = f.dir.path().join("inspection-works");
    let stop = Arc::new(AtomicBool::new(false));
    let (wake, receive) = std::sync::mpsc::channel();
    f.runner.set_exit_wake(wake);
    let before = std::time::Instant::now();
    assert_eq!(
        f.runner.teardown_images_in(before),
        std::time::Duration::MAX
    );
    f.runner
        .queue_teardown_images([id.clone(), protected.clone(), retried.clone()].into_iter());
    receive
        .try_recv()
        .expect("new teardown deadline must wake the service");
    assert_eq!(
        f.runner.teardown_images_in(before),
        f.runner.teardown_grace()
    );
    let release_clone = release.clone();
    let id_clone = id.clone();
    f.fake.on_call(move |_, op| {
        if op == "inspect_image wrq-job:current" && !release_clone.exists() {
            return Some(Err(std::io::Error::other("engine fault")));
        }
        if op == format!("delete_image {id_clone}") {
            return Some(Err(std::io::Error::other("lost-reply")));
        }
        None
    });
    let at = std::time::Instant::now() + std::time::Duration::from_secs(120);
    f.runner.remove_teardown_images(at, &stop).unwrap_err();
    assert!(!f
        .fake
        .calls()
        .iter()
        .any(|call| call.starts_with("delete_image")));
    assert!(
        f.runner.teardown_images_due(at),
        "fault dropped due teardown"
    );
    fs::write(release, "").unwrap();
    let claims = f.runner.image_claims();
    let lock = claims.open_lock().unwrap();
    lock.lock().unwrap();
    f.runner.remove_teardown_images(at, &stop).unwrap();
    assert!(f.runner.teardown_images_due(at));
    drop(lock);
    f.runner.remove_teardown_images(at, &stop).unwrap();
    assert!(f.exists(&id) && f.exists(&protected));
    assert!(
        !f.exists(&retried),
        "teardown did not remove the requeued image"
    );
    assert!(!f.runner.teardown_images_due(at));
    assert!(f
        .runner
        .image_claims()
        .sweep_candidates(&[id])
        .unwrap()
        .is_empty());
    f.docker(&["image", "rm", "wrq-job:current"]);
}

// r[verify cluster.image-hygiene]
#[test]
fn image_hygiene_reports_unique_images_and_the_last_sweep() {
    let mut f = Fixture::new();
    f.runner.config.image_count_warn = 2;
    let old = f.dangling_job("job:old");
    let recent = f.image("job:recent", "job", "7000000");
    f.reassign_tag("custom:alias", &recent);
    // Fake Docker pulls the unlabelled FROM image: it counts too.
    f.fake.image("scratch", f.dir.path());
    f.fake.set_image_size(&old, 20);
    f.fake.set_image_size(&recent, 70);
    f.fake.set_image_size("scratch", 9);
    let stop = Arc::new(AtomicBool::new(false));
    assert!(f.runner.image_report().is_none());
    f.runner.sweep_images(NOW, &stop).unwrap();
    assert!(!f.exists(&old));
    let report = f.runner.image_report().unwrap();
    assert_eq!(
        (report.count, report.wrq_count, report.total_bytes),
        (2, 1, 79)
    );
    assert_eq!(
        (report.sweep_ms, report.removed, report.warn),
        (NOW, 1, false)
    );

    f.runner.config.image_count_warn = 1;
    f.runner.sweep_images(NOW + 1, &stop).unwrap();
    let report = f.runner.image_report().unwrap();
    assert_eq!(
        (report.sweep_ms, report.removed, report.warn),
        (NOW + 1, 0, true)
    );
    assert_eq!(report.total_bytes, 79);
    assert_eq!(report.kept["not managed by wrq"], 1);
    assert_eq!(report.kept["multiple tags"], 1);
    assert_eq!(report.dangling, Some(0));
    assert_eq!(report.no_progress_passes, Some(1));
    f.runner.sweep_images(NOW + 2, &stop).unwrap();
    f.runner.sweep_images(NOW + 3, &stop).unwrap();
    assert_eq!(f.runner.image_report().unwrap().no_progress_passes, Some(3));
    f.runner.config.image_count_warn = 2;
    f.runner.sweep_images(NOW + 4, &stop).unwrap();
    assert_eq!(f.runner.image_report().unwrap().no_progress_passes, None);
    f.docker(&["image", "rm", "custom:alias"]);
    f.docker(&["image", "rm", "job:recent"]);
}

#[test]
fn image_hygiene_reports_which_engine_read_stopped_the_sweep() {
    let mut f = Fixture::new();
    f.runner.config.image_count_warn = 0;
    let old = f.image("job:old", "job", "100");
    f.fake.on_call(|_, op| {
        if op.starts_with("list_containers") {
            return Some(Err(std::io::Error::other("private engine diagnostic")));
        }
        None
    });
    let stop = Arc::new(AtomicBool::new(false));
    let error = f.runner.sweep_images(NOW, &stop).unwrap_err();
    assert!(error.to_string().contains("private engine diagnostic"));
    let report = f.runner.image_report().unwrap();
    assert!(report.warn);
    assert_eq!((report.wrq_count, report.removed), (1, 0));
    assert_eq!(
        report.sweep_error.as_deref(),
        Some("could not check images used by containers")
    );
    f.docker(&["image", "rm", &old]);
}

#[test]
fn runner_image_smoke_cleanup_respects_stage_ownership_and_an_inventory_timeout() {
    let f = Fixture::new();
    let job = "runner-image-smoke-00010001";
    let compose = include_str!("../../../../../../docker.compose/runner-image-smoke.yml");
    assert!(compose.contains("BUILD_ID: \"runner-image-smoke-${WRQ_JOB_ID:?"));
    let dockerfile = include_str!("../../../../../../docker/runner.Dockerfile");
    let base = f.image("wrq-job:current", "ci-image", "100");
    let mut stages = Vec::new();
    for (name, heavy_step) in [("web", "\nRUN just web-test"), ("build", "\nRUN printf ")] {
        let marker = format!(" AS {name}\n");
        let (before, stage) = dockerfile.split_once(&marker).unwrap();
        assert!(before.lines().last().unwrap().starts_with("FROM "));
        let stage = stage.split("\nFROM ").next().unwrap();
        let (definition, _) = stage.split_once(heavy_step).unwrap();
        assert!(definition.lines().any(|line| line == "ARG BUILD_ID"));
        let ownership = definition
            .lines()
            .find_map(|line| line.strip_prefix("LABEL wrq.runner.build="))
            .expect("stage needs its build marker before the expensive RUN");
        assert_eq!(ownership, "${BUILD_ID}");
        assert!(!stage.contains("wrq.managed"));
        let tag = format!("smoke-stage:{name}");
        f.docker(&[
            "build",
            "--tag",
            &tag,
            "--label",
            &format!("wrq.runner.build={job}"),
            "--",
            f.dir.path().to_str().unwrap(),
        ]);
        let id = f.docker(&["image", "inspect", "--format", "{{.Id}}", &tag]);
        f.reassign_tag(&tag, &base);
        stages.push(id);
    }
    // The prepared final image carries the ordinary managed job labels, not the stage marker.
    let tag = crate::image_build::shared_image(f.runner.instance(), &"a".repeat(64));
    f.fake.images(
        [(
            tag.clone(),
            [
                ("wrq.managed".into(), "true".into()),
                ("wrq.component".into(), "job".into()),
                ("wrq.created".into(), "100".into()),
                ("wrq.image.runner".into(), f.runner.instance().into()),
            ]
            .into(),
        )],
        f.dir.path(),
    );
    let final_id = f.docker(&["image", "inspect", "--format", "{{.Id}}", &tag]);
    let stop = Arc::new(AtomicBool::new(false));
    let ages = f.runner.configured_sweep_ages();
    let unblock = f.dir.path().join("inventory-ready");
    let unblock_clone = unblock.clone();
    f.fake.on_call(move |_, op| {
        if op == "list_images" && !unblock_clone.exists() {
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "fixture: image inventory timed out",
            )));
        }
        None
    });
    let mut report = crate::ImagePrunePreview::default();
    let error = f
        .runner
        .clean_job_images(NOW, None, &stop, &mut report, ages, |_| {})
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("fixture: image inventory timed out"));
    assert_eq!(report.would_remove, 0);
    assert!(f.exists(&final_id));
    assert!(stages.iter().all(|id| f.exists(id)));
    assert!(!f
        .fake
        .calls()
        .iter()
        .any(|call| call.starts_with("image rm")));

    fs::write(unblock, "").unwrap();
    let preview = f.runner.preview_job_images(NOW, None, &stop, ages).unwrap();
    assert_eq!(preview.would_remove, 1, "{}", preview.text);
    assert!(preview.text.contains(&final_id));
    f.runner
        .sweep_images_with_versions(NOW, &stop, None, None, None)
        .unwrap();
    assert!(
        f.exists(&final_id),
        "standalone sweep cannot check queued build keys"
    );
    f.runner.sweep_images(NOW, &stop).unwrap();
    assert!(!f.exists(&final_id));
    assert!(f.exists(&base));
    for id in stages {
        assert!(f.exists(&id));
        f.docker(&["image", "rm", &id]);
    }
    for tag in ["smoke-stage:web", "smoke-stage:build", "wrq-job:current"] {
        f.docker(&["image", "rm", tag]);
    }
}
