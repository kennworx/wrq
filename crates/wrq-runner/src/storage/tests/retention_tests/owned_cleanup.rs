#[test]
fn a_runners_sweep_never_removes_another_runners_resources() {
    let root = tempfile::tempdir().unwrap();
    for generous in [false, true] {
        for (instance, theirs) in [(ME, "theirs"), (OTHER, "mine")] {
            let daemon = Fake::new(generous, two_runners());
            runner_of(&root, instance).sweep_with(&daemon, &[]).unwrap();
            let removed = daemon.removed();
            assert_eq!(removed.len(), 3, "generous={generous}: {removed:?}");
            assert!(removed.iter().all(|r| !r.ends_with(theirs)), "{removed:?}");
        }
    }
}

// r[verify jobs.orphan-scope]
#[test]
fn the_sweep_still_removes_this_runners_own_orphans() {
    let root = tempfile::tempdir().unwrap();
    let mut objects = two_runners();
    let fresh = json!({"wrq.job": "fresh", "wrq.created": u64::MAX.to_string()});
    for (id, labels) in [
        ("container-active", labels(Some(ME), "host1", "active")),
        ("container-persistent", {
            let mut l = labels(Some(ME), "host1", "gone");
            l["wrq.persistent"] = "true".into();
            l
        }),
        ("container-fresh", {
            let mut l = labels(Some(ME), "host1", "fresh");
            l["wrq.created"] = fresh["wrq.created"].clone();
            l
        }),
        (
            "container-renamed-host",
            labels(Some(ME), "other-host", "gone"),
        ),
    ] {
        objects.push(Object {
            kind: "container",
            id,
            labels,
        });
    }
    objects.push(Object {
        kind: "image",
        id: "image-mine",
        labels: image_labels(Some(ME), "host1", "gone"),
    });
    objects.push(Object {
        kind: "image",
        id: "image-theirs",
        labels: image_labels(Some(OTHER), "host1", "gone"),
    });
    objects.push(Object {
        kind: "image",
        id: "image-legacy",
        labels: image_labels(None, "host1", "gone"),
    });
    let runner = runner_of(&root, ME);
    let empty = BTreeSet::new();
    runner
        .retention_store()
        .unwrap()
        .save_retention(&empty, &["active".into()].into(), &empty, None)
        .unwrap();
    let daemon = Fake::new(true, objects);
    runner.sweep_with(&daemon, &[]).unwrap();
    // The images are ambiguous without an attempt that built them, so they are left in place.
    assert_eq!(
        daemon.removed(),
        [
            "container container-mine",
            "network network-mine",
            "volume volume-mine"
        ]
    );
    let log = std::fs::read_to_string(root.path().join("sweep.log")).unwrap();
    assert_eq!(
        log.trim(),
        "image image-mine for job gone: ambiguous, left in place"
    );
}

#[test]
fn legacy_objects_without_a_runner_label_are_not_swept() {
    let root = tempfile::tempdir().unwrap();
    let legacy: Vec<Object> = [
        ("container", "old-container"),
        ("network", "old-network"),
        ("volume", "old-volume"),
    ]
    .into_iter()
    .map(|(kind, id)| Object {
        kind,
        id,
        labels: labels(None, "host1", "gone"),
    })
    .collect();
    let daemon = Fake::new(true, legacy);
    runner_of(&root, ME).sweep_with(&daemon, &[]).unwrap();
    assert_eq!(daemon.removed(), Vec::<String>::new());
}

#[test]
fn owned_needs_this_runners_id_and_host() {
    let own = labels(Some(ME), "host1", "j");
    assert!(owned(Some(&own), ME, "host1"));
    assert!(!owned(Some(&own), OTHER, "host1"));
    assert!(!owned(Some(&own), ME, "elsewhere"));
    assert!(!owned(Some(&labels(None, "host1", "j")), ME, "host1"));
    assert!(!owned(None, ME, "host1"));
}

/// Objects of a Docker host that are not this runner's, whatever their kind: another tenant's
/// with no wrq label at all (and one that borrows only the host and job names), another runner's, and
/// a legacy wrq object made before the runner id existed.
fn not_mine(job: &str) -> Vec<Object> {
    let mut objects = Vec::new();
    for kind in ["container", "network", "volume"] {
        for (suffix, labels) in [
            ("bare", json!({})),
            (
                "demo",
                json!({"com.docker.compose.project": "demo", "org.example.tenant": "demo"}),
            ),
            (
                "names-only",
                json!({"wrq.host": "host1", "wrq.job": job, "wrq.created": "1"}),
            ),
            ("other-runner", labels(Some(OTHER), "host1", job)),
            ("legacy", labels(None, "host1", job)),
        ] {
            let id: &'static str = Box::leak(format!("{kind}-{suffix}").into_boxed_str());
            objects.push(Object { kind, id, labels });
        }
    }
    for (suffix, labels) in [
        ("bare", json!({})),
        ("other-runner", image_labels(Some(OTHER), "host1", job)),
        ("legacy", image_labels(None, "host1", job)),
    ] {
        let id: &'static str = Box::leak(format!("image-{suffix}").into_boxed_str());
        objects.push(Object {
            kind: "image",
            id,
            labels,
        });
    }
    objects
}

// r[verify jobs.orphan-scope]
#[test]
fn a_sweep_never_removes_an_object_without_its_own_runner_id() {
    let root = tempfile::tempdir().unwrap();
    for generous in [false, true] {
        let mut objects = not_mine("gone");
        let held = objects.len();
        objects.push(Object {
            kind: "container",
            id: "container-mine",
            labels: labels(Some(ME), "host1", "gone"),
        });
        let daemon = Fake::new(generous, objects);
        runner_of(&root, ME).sweep_with(&daemon, &[]).unwrap();
        // Only the control object goes; none of the `held` others is removed, left in a log or touched.
        assert_eq!(
            daemon.removed(),
            ["container container-mine"],
            "{held} objects held"
        );
    }
    assert!(!root.path().join("sweep.log").exists());
}

// r[verify jobs.cleanup-ownership]
#[test]
fn a_job_cleanup_removes_only_its_own_labelled_objects() {
    let root = tempfile::tempdir().unwrap();
    let mut objects = not_mine("j1");
    let mut mine = Vec::new();
    for (kind, id) in [
        ("container", "container-j1"),
        ("network", "network-j1"),
        ("volume", "volume-j1"),
    ] {
        mine.push(Object {
            kind,
            id,
            labels: labels(Some(ME), "host1", "j1"),
        });
    }
    // Mine but a persistent volume, mine but another job's, mine but on another host, and an image
    // of mine that this attempt did not build.
    let mut persistent = labels(Some(ME), "host1", "j1");
    persistent["wrq.persistent"] = "true".into();
    mine.push(Object {
        kind: "volume",
        id: "volume-persistent",
        labels: persistent,
    });
    mine.push(Object {
        kind: "container",
        id: "container-j2",
        labels: labels(Some(ME), "host1", "j2"),
    });
    mine.push(Object {
        kind: "container",
        id: "container-elsewhere",
        labels: labels(Some(ME), "elsewhere", "j1"),
    });
    mine.push(Object {
        kind: "image",
        id: "image-built",
        labels: image_labels(Some(ME), "host1", "j1"),
    });
    mine.push(Object {
        kind: "image",
        id: "image-not-built",
        labels: image_labels(Some(ME), "host1", "j1"),
    });
    objects.extend(mine);
    let runner = runner_of(&root, ME);
    for generous in [false, true] {
        let mut attempt = attempt();
        attempt.id = "j1".into();
        attempt.host = "host1".into();
        attempt.built_images = vec!["image-built".into()];
        std::fs::create_dir_all(runner.directory("j1")).unwrap();
        let daemon = Fake::new(
            generous,
            objects
                .iter()
                .map(|o| Object {
                    labels: o.labels.clone(),
                    ..*o
                })
                .collect(),
        );
        runner.cleanup_with(&daemon, &mut attempt).unwrap();
        assert_eq!(
            daemon.removed(),
            [
                "container container-j1",
                "image image-built",
                "network network-j1",
                "volume volume-j1"
            ],
            "generous={generous}"
        );
        assert!(attempt.cleaned);
    }
}

#[test]
fn cleanup_save_failure_keeps_sample_for_retry() {
    let root = tempfile::tempdir().unwrap();
    let runner = runner_of(&root, ME);
    let mut attempt = attempt();
    attempt.id = "j1".into();
    let original = attempt.clone();
    runner.sampled.record_jobs(
        &[crate::docker::RunningJob {
            id: "container".into(),
            job: "j1".into(),
            name: "main".into(),
            service: None,
            kind: None,
        }],
        &[(
            "container".into(),
            crate::stats::Reading {
                written: Some([("8:0".into(), 123)].into()),
                ..Default::default()
            },
        )],
    );
    let daemon = Fake::new(false, Vec::new());
    let db_blocker = root.path().join("attempts.sqlite");
    std::fs::create_dir_all(&db_blocker).unwrap();
    assert!(runner.cleanup_with(&daemon, &mut attempt).is_err());
    assert_eq!(runner.sampled.written_total("j1"), Some(123));
    std::fs::remove_dir_all(&db_blocker).unwrap();
    std::fs::create_dir_all(runner.directory("j1")).unwrap();
    let mut retry = original;
    runner.cleanup_with(&daemon, &mut retry).unwrap();
    assert_eq!(runner.attempt("j1").unwrap().written_bytes, Some(123));
}

#[test]
fn quota_cleanup_rejects_unowned_scratch_path() {
    let root = tempfile::tempdir().unwrap();
    let runner = runner_of(&root, ME);
    let mut attempt = attempt();
    attempt.scratch_dir = Some(root.path().join("foreign/project/job"));
    let daemon = Fake::new(false, Vec::new());
    let error = runner.cleanup_with(&daemon, &mut attempt).unwrap_err();
    assert!(error
        .to_string()
        .contains("invalid saved scratch directory"));
    assert!(!attempt.cleaned);
}

/// What a job's own processes made carries the job's id as `wrq.ci.run` (the CI shim labels a test's
/// containers, networks and volumes so), and the labels of the test's runner, not the job's runner. The
/// job's cleanup removes it, containers first, and leaves a persistent volume, another run's objects and
/// anything that is not `wrq.managed`, however the daemon lists.
#[test]
fn a_job_cleanup_removes_what_its_processes_made_under_its_ci_run_label() {
    let root = tempfile::tempdir().unwrap();
    let made = |run: &str| json!({"wrq.managed": "true", "wrq.ci.run": run, "wrq.runner": OTHER});
    let mut persistent = made("j1");
    persistent["wrq.persistent"] = "true".into();
    let objects = || {
        vec![
            Object {
                kind: "container",
                id: "inner-container",
                labels: made("j1"),
            },
            Object {
                kind: "network",
                id: "inner-network",
                labels: made("j1"),
            },
            Object {
                kind: "volume",
                id: "inner-volume",
                labels: made("j1"),
            },
            Object {
                kind: "volume",
                id: "inner-persistent",
                labels: persistent.clone(),
            },
            Object {
                kind: "network",
                id: "other-run-network",
                labels: made("j2"),
            },
            Object {
                kind: "network",
                id: "script-run-network",
                labels: made("wrq-ci-1-2-3"),
            },
            Object {
                kind: "network",
                id: "unmanaged-network",
                labels: json!({"wrq.ci.run": "j1"}),
            },
            Object {
                kind: "network",
                id: "demo-network",
                labels: json!({"org.example.tenant": "demo"}),
            },
        ]
    };
    let runner = runner_of(&root, ME);
    for generous in [false, true] {
        let mut attempt = attempt();
        attempt.id = "j1".into();
        attempt.host = "host1".into();
        std::fs::create_dir_all(runner.directory("j1")).unwrap();
        let daemon = Fake::new(generous, objects());
        runner.cleanup_with(&daemon, &mut attempt).unwrap();
        assert_eq!(
            daemon.removed(),
            [
                "container inner-container",
                "network inner-network",
                "volume inner-volume"
            ],
            "generous={generous}"
        );
        assert!(attempt.cleaned);
    }
}

/// A daemon that lists one more container than it holds: gone by the time it is inspected.
struct Vanishing(Fake);

impl Docker for Vanishing {
    fn list_images(&self) -> Result<Vec<ImageInfo>> {
        self.0.list_images()
    }
    fn dangling_images(&self) -> Result<BTreeSet<String>> {
        self.0.dangling_images()
    }
    fn images_in_use(&self) -> Result<BTreeSet<String>> {
        self.0.images_in_use()
    }
    fn untag_image(&self, reference: &str) -> Result<()> {
        self.0.untag_image(reference)
    }
    fn remove_image_by_id(&self, id: &str) -> Result<ImageRemoval> {
        self.0.remove_image_by_id(id)
    }
    fn wait_container(&self, name: &str) -> Result<crate::docker::WaitHandle> {
        self.0.wait_container(name)
    }
    fn list_runner(&self, kind: &str, runner: &str, job: Option<&str>) -> Result<Vec<String>> {
        let mut ids = self.0.list_runner(kind, runner, job)?;
        if kind == "container" {
            ids.insert(0, "container-vanished".into());
        }
        Ok(ids)
    }
    fn list_label(&self, kind: &str, key: &str, value: &str) -> Result<Vec<String>> {
        self.0.list_label(kind, key, value)
    }
    fn inspect(&self, kind: &str, id: &str) -> Result<Value> {
        self.0.inspect(kind, id)
    }
    fn remove(&self, kind: &str, id: &str) -> Result<()> {
        self.0.remove(kind, id)
    }
    fn remove_image(&self, id: &str, claims: &crate::Claims) -> Result<bool> {
        self.0.remove_image(id, claims)
    }
}

#[test]
fn an_object_that_vanishes_before_its_inspect_is_skipped_not_fatal() {
    let root = tempfile::tempdir().unwrap();
    let mut objects = vec![Object {
        kind: "container",
        id: "container-mine",
        labels: labels(Some(ME), "host1", "gone"),
    }];
    objects.extend(not_mine("gone"));
    let daemon = Vanishing(Fake::new(false, objects));
    runner_of(&root, ME).sweep_with(&daemon, &[]).unwrap();
    assert_eq!(daemon.0.removed(), ["container container-mine"]);
}
