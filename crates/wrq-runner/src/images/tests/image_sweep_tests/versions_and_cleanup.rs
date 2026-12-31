fn runner_image(f: &Fixture, version: &str, owner: &str) -> (String, String) {
    let tag = format!("localhost/wrq-runner:{version}");
    f.docker(&[
        "build",
        "--tag",
        &tag,
        "--label",
        "wrq.managed=true",
        "--label",
        "wrq.component=runner-image",
        "--label",
        &format!("wrq.version={version}"),
        "--label",
        &format!("wrq.runner={owner}"),
        "--label",
        &format!("wrq.host={}", f.runner.config().host),
        "--",
        f.dir.path().to_str().unwrap(),
    ]);
    let id = f.docker(&["image", "inspect", "--format", "{{.Id}}", &tag]);
    (tag, id)
}

#[test]
fn runner_version_sweep_never_deletes_a_replacement_tag_or_a_dual_tag_build() {
    let mut f = Fixture::new();
    let (_, configured) = runner_image(&f, "1.0.4", "owner");
    f.runner = Runner::open(
        f.dir.path().join("attempts"),
        RunnerConfig {
            image_names: vec![configured.strip_prefix("sha256:").unwrap().to_owned()],
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let (old_tag, old) = runner_image(&f, "1.0.0", "owner");
    let (_, dual) = runner_image(&f, "1.0.1", "owner");
    f.reassign_tag("localhost/wrq-runner:deploy-one", &dual);
    let (_, used) = runner_image(&f, "1.0.2", "owner");
    f.docker(&["create", "--name", "uses-runner", &used, "true"]);
    let (_, foreign) = runner_image(&f, "1.0.3", "another-runner");
    let (_, p2) = runner_image(&f, "2.0.0", "owner");
    let (_, p1) = runner_image(&f, "3.0.0", "owner");
    let (_, current) = runner_image(&f, "4.0.0", "owner");
    let (_, future) = runner_image(&f, "5.0.0", "owner");
    let (_, selected) = runner_image(&f, "0.9.0", "owner");
    let replacement = f.image("tenant:replacement", "", "100");
    let replacement_clone = replacement.clone();
    let old_tag_clone = old_tag.clone();
    f.fake.on_call(move |engine, op| {
        if op.starts_with("delete_image ") {
            let _ = engine.docker(&["tag", &replacement_clone, &old_tag_clone]);
        }
        None
    });
    let policy = super::VersionImages::new("owner", "4.0.0", vec!["0.9.0".into()]);
    f.runner
        .sweep_images_with_versions(
            NOW,
            &Arc::new(AtomicBool::new(false)),
            Some(&policy),
            None,
            None,
        )
        .unwrap();
    assert!(!f.exists(&old));
    assert_eq!(
        f.docker(&["image", "inspect", "--format", "{{.Id}}", &old_tag]),
        replacement
    );
    assert!(f.exists(&dual));
    assert!(f.exists(&used));
    f.fake.clear_hook();
    f.docker(&["rm", "uses-runner"]);
    f.docker(&["image", "rm", &old_tag]);
    f.docker(&["image", "rm", "localhost/wrq-runner:deploy-one"]);
    for id in [
        &dual,
        &used,
        &configured,
        &foreign,
        &p2,
        &p1,
        &current,
        &future,
        &selected,
        &replacement,
    ] {
        assert!(f.exists(id), "lost {id}");
        f.docker(&["image", "rm", id]);
    }
}

#[test]
fn failed_configured_inspect_prevents_sweep_and_cleanup_deletion() {
    let mut f = Fixture::new();
    let (_, old) = runner_image(&f, "1.0.0", "owner");
    let (_, p2) = runner_image(&f, "2.0.0", "owner");
    let (_, p1) = runner_image(&f, "3.0.0", "owner");
    let job = f.image("job:old", "job", "100");
    f.runner = Runner::open(
        f.dir.path().join("attempts"),
        RunnerConfig {
            image_names: vec!["bad-reference".into()],
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    f.fake.on_call(|_, op| {
        if op == "inspect_image bad-reference" {
            return Some(Err(std::io::Error::other("invalid reference format")));
        }
        None
    });
    let policy = super::VersionImages::new("owner", "4.0.0", vec![]);
    let stop = Arc::new(AtomicBool::new(false));
    f.runner
        .sweep_images_with_versions(NOW, &stop, Some(&policy), None, None)
        .unwrap_err();
    let report = f.runner.image_report().unwrap();
    assert_eq!(
        report.sweep_error.as_deref(),
        Some("could not resolve configured image references")
    );
    let mut report = crate::ImagePrunePreview::default();
    f.runner
        .clean_job_images(
            NOW,
            None,
            &stop,
            &mut report,
            f.runner.configured_sweep_ages(),
            |_| {},
        )
        .unwrap_err();
    assert_eq!(report.would_remove, 0);
    f.runner
        .remove_job_image(&crate::docker::Local, &job)
        .unwrap_err();
    assert!(!f
        .fake
        .calls()
        .iter()
        .any(|call| call.starts_with("image rm")));
    for id in [&job, &old, &p2, &p1] {
        assert!(f.exists(id), "lost {id}");
        f.docker(&["image", "rm", id]);
    }
}

// r[verify cluster.image-preview]
#[test]
fn job_image_cleanup_matches_large_preview_in_bounded_batches() {
    let mut f = Fixture::new();
    // 33 removable images cross the 32-row removal limit. Four kept images
    // exercise the exclusions and take inventory one row past its test cap of 36.
    f.fake.images(
        (0..37).map(|index| {
            let component = match index {
                1 => "job-base-image",
                2 => "",
                _ => "job",
            };
            let labels = if component.is_empty() {
                Default::default()
            } else {
                [
                    ("wrq.managed".into(), "true".into()),
                    ("wrq.component".into(), component.into()),
                    (
                        "wrq.created".into(),
                        if index == 4 { "7199999" } else { "7000000" }.into(),
                    ),
                ]
                .into()
            };
            (format!("job:{index}"), labels)
        }),
        f.dir.path(),
    );
    // Stopped containers count too.
    f.docker(&["create", "--name", "uses-job", "job:3", "true"]);
    let stop = Arc::new(AtomicBool::new(false));
    f.runner.config.image_inspect_batch = std::num::NonZeroUsize::new(36).unwrap();
    let preview = f
        .runner
        .preview_job_images(NOW, Some(1), &stop, f.runner.configured_sweep_ages())
        .unwrap();
    assert_eq!(preview.would_remove, 33);
    assert_eq!(preview.keep, 4);
    for details in [
        "Newest:",
        "Oldest:",
        "1: not managed by wrq",
        "1: used by a container",
        "1: base, alias, pinned or configured image",
        "1: not sweep eligible (component, owner or age)",
    ] {
        assert!(
            preview.text.contains(details),
            "missing {details}: {}",
            preview.text
        );
    }
    let preview_calls = f.fake.calls();
    assert!(!preview_calls
        .iter()
        .any(|call| call.starts_with("delete_image ")));
    assert!(
        preview_calls.iter().any(|call| call == "list_images"),
        "preview inventory"
    );
    let mut report = crate::ImagePrunePreview::default();
    f.runner
        .clean_job_images(
            NOW,
            Some(1),
            &stop,
            &mut report,
            f.runner.configured_sweep_ages(),
            |_| {},
        )
        .unwrap();
    assert_eq!(
        (report.would_remove, report.bytes),
        (preview.would_remove, preview.bytes)
    );
    let calls = f.fake.calls();
    let cleanup_calls = &calls[preview_calls.len()..];
    let removed_ids: Vec<_> = cleanup_calls
        .iter()
        .filter_map(|call| call.strip_prefix("delete_image "))
        .collect();
    assert!(removed_ids.iter().all(|id| id.starts_with("sha256:")));
    assert_eq!(removed_ids.len(), 33, "cleanup removals");
    assert!(!f.exists("job:0"));
    for kept in ["job:1", "job:2", "job:3", "job:4"] {
        assert!(f.exists(kept));
    }
    f.docker(&["rm", "uses-job"]);
}

// r[verify cluster.image-cleanup]
#[test]
fn job_image_cleanup_holds_both_locks_and_rechecks_changed_tags() {
    let f = Fixture::new();
    let id = f.image("job:old", "job", "100");
    let alias_lock = crate::image_build::alias_lock(&f.runner.builds.alias_lock_path()).unwrap();
    let claim_lock = f.runner.image_claims().open_lock().unwrap();
    let stop = Arc::default();
    let mut report = crate::ImagePrunePreview::default();
    f.runner
        .clean_job_images(
            NOW,
            None,
            &stop,
            &mut report,
            f.runner.configured_sweep_ages(),
            |line| {
                assert!(matches!(
                    alias_lock.try_lock(),
                    Err(fs::TryLockError::WouldBlock)
                ));
                assert!(matches!(
                    claim_lock.try_lock(),
                    Err(fs::TryLockError::WouldBlock)
                ));
                if line.starts_with("Would remove") {
                    // A direct writer violates the acknowledgement but can still be detected before dispatch.
                    f.docker(&["tag", &id, "example:current"]);
                }
            },
        )
        .unwrap();
    assert_eq!(report.would_remove, 0);
    assert!(report.text.contains("skipped 1 with changed tags"));
    assert!(f.exists("example:current"));
    f.docker(&["image", "rm", "example:current"]);
    f.docker(&["image", "rm", &id]);
    alias_lock.try_lock().unwrap();
    assert!(f
        .runner
        .clean_job_images(
            NOW,
            None,
            &stop,
            &mut report,
            f.runner.configured_sweep_ages(),
            |_| {}
        )
        .unwrap_err()
        .to_string()
        .contains("cannot fence alias"));
    alias_lock.unlock().unwrap();
    claim_lock.try_lock().unwrap();
    assert!(f
        .runner
        .clean_job_images(
            NOW,
            None,
            &stop,
            &mut report,
            f.runner.configured_sweep_ages(),
            |_| {}
        )
        .unwrap_err()
        .to_string()
        .contains("cannot fence prepared"));
}

// r[verify cluster.image-cleanup]
// r[verify cluster.image-reservation]
#[test]
fn job_image_cleanup_reports_earlier_batches_and_reserves_the_failed_batch() {
    let f = Fixture::new();
    let failed = f.image("job:failed", "job", "1");
    f.fake.set_image_size("job:failed", 10);
    for index in 0..32 {
        let tag = format!("job:{index}");
        f.image(&tag, "job", "100");
        f.fake.set_image_size(&tag, 10);
    }
    let failed_clone = failed.clone();
    f.fake.on_call(move |_, op| {
        if op == format!("delete_image {failed_clone}") {
            return Some(Err(std::io::Error::other("lost reply")));
        }
        None
    });
    let mut report = crate::ImagePrunePreview::default();
    let error = f
        .runner
        .clean_job_images(
            NOW,
            None,
            &Arc::default(),
            &mut report,
            f.runner.configured_sweep_ages(),
            |_| {},
        )
        .unwrap_err();
    assert!(error.to_string().contains("lost reply"));
    assert_eq!(report.would_remove, 32);
    assert_eq!(report.bytes, 320);
    let next = f
        .runner
        .preview_job_images(
            NOW,
            None,
            &Arc::new(AtomicBool::new(false)),
            f.runner.configured_sweep_ages(),
        )
        .unwrap();
    assert_eq!(next.would_remove, 0);
    assert!(next.text.contains("1: claimed or reserved"));
    f.docker(&["image", "rm", "job:failed"]);
}
