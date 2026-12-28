use crate::{docker::Docker as _, MockEngine, MockEngineGuard, Runner, RunnerConfig};
use std::{
    fs,
    sync::{atomic::AtomicBool, Arc},
};

const NOW: u64 = 7_200_000;

#[test]
fn image_sweep_cancels_before_the_first_read_and_leaves_a_busy_claim_store_alone() {
    let f = Fixture::new();
    let old = f.dangling_job("job:old");
    let before = f.fake.calls();
    assert!(f
        .runner
        .sweep_images(NOW, &Arc::new(AtomicBool::new(true)))
        .is_err());
    let pass = f.runner.sweep_pass_lock().unwrap();
    pass.lock().unwrap();
    f.runner
        .sweep_images(NOW, &Arc::new(AtomicBool::new(true)))
        .unwrap();
    assert_eq!(f.fake.calls(), before);
    drop(pass);
    let alias = crate::image_build::alias_lock(&f.runner.builds.alias_lock_path()).unwrap();
    alias.lock().unwrap();
    f.runner.sweep_images(NOW, &Arc::default()).unwrap();
    assert!(f.exists(&old));
    drop(alias);
    let lock = fs::File::create(f.dir.path().join("attempts/image-claims.lock")).unwrap();
    lock.lock().unwrap();
    f.runner
        .sweep_images(NOW, &Arc::new(AtomicBool::new(false)))
        .unwrap();
    assert!(f.exists(&old));
    let report = f.runner.image_report().unwrap();
    assert_eq!(report.removed, 0);
    drop(lock);
    f.docker(&["image", "rm", &old]);
}

#[test]
fn image_sweep_respects_configured_ids_digests_and_tags() {
    let mut image = crate::docker::ImageInfo {
        id: "sha256:example".into(),
        size: 0,
        created: None,
        repo_tags: Vec::new(),
        repo_digests: vec!["localhost/engine@sha256:example".into()],
        labels: Default::default(),
    };
    assert!(super::protected_image(&image, &[image.id.clone()]));
    assert!(super::protected_image(
        &image,
        &["engine@sha256:example".into()]
    ));
    image.repo_tags = vec!["localhost/custom:build".into()];
    assert!(super::protected_image(&image, &["custom:build".into()]));
    assert!(!super::protected_image(&image, &["custom:other".into()]));
}

#[test]
fn sweep_and_one_time_cleanup_keep_a_configured_job_image() {
    let f = Fixture::new();
    let reference = "docker.io/library/custom-job:latest";
    *f.runner.try_reload_images().unwrap() = vec![reference.into()];
    let tag = "custom-job:latest";
    let id = f.image(tag, "job", "100");
    f.fake.on_call(|_, op| {
        if op == "inspect_image broken" {
            return Some(Err(std::io::Error::other("engine failure")));
        }
        None
    });
    let inspected = crate::docker::inspect_images(&[reference.into()]).unwrap();
    assert_eq!(inspected[0].id, id);
    assert_eq!(inspected[0].repo_tags, [tag]);
    assert!(!inspected[0].configured(&[reference.into()]));
    let obsolete = f.dangling_job("job:obsolete");
    let stop = Arc::new(AtomicBool::new(false));
    let ages = f.runner.configured_sweep_ages();
    let preview = f.runner.preview_job_images(NOW, None, &stop, ages).unwrap();
    assert_eq!(preview.would_remove, 1);
    assert!(preview
        .text
        .contains("1: base, alias, pinned or configured image"));
    f.runner.sweep_images(NOW, &stop).unwrap();
    assert!(f.exists(&id));
    assert!(!f.exists(&obsolete));
    let obsolete = f.image("job:obsolete", "job", "100");
    let mut report = crate::ImagePrunePreview::default();
    f.runner
        .clean_job_images(NOW, None, &stop, &mut report, ages, |_| {})
        .unwrap();
    assert_eq!(report.would_remove, 1);
    assert!(!f.exists(&obsolete));
    assert!(!f
        .runner
        .remove_job_image(&crate::docker::Local, &id)
        .unwrap());
    assert!(f.exists(&id));
    f.docker(&["image", "rm", tag]);
    assert!(f
        .runner
        .remove_job_image(&crate::docker::Local, &id)
        .unwrap());
    let ordinary = f.image("job:ordinary", "job", "100");
    assert!(f
        .runner
        .remove_job_image(&crate::docker::Local, &ordinary)
        .unwrap());
    assert!(!f.exists(&ordinary));
    let error = f
        .runner
        .remove_job_image(&crate::docker::Local, "broken")
        .unwrap_err();
    assert!(error.to_string().contains("engine failure"));
}

struct Fixture {
    fake: MockEngineGuard,
    dir: tempfile::TempDir,
    runner: Runner,
}

impl Fixture {
    fn new() -> Self {
        let fake = MockEngine::install();
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        fs::write(dir.path().join("Dockerfile"), "FROM scratch\n").unwrap();
        let runner = Runner::open(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
        Self { fake, dir, runner }
    }

    fn docker(&self, args: &[&str]) -> String {
        let result = self.fake.docker(args);
        assert_eq!(result.code, 0, "{args:?}");
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    }

    fn image(&self, tag: &str, component: &str, created: &str) -> String {
        let mut args = vec!["build", "--tag", tag];
        let labels = [
            format!("wrq.component={component}"),
            format!("wrq.created={created}"),
        ];
        if !component.is_empty() {
            args.extend([
                "--label",
                "wrq.managed=true",
                "--label",
                &labels[0],
                "--label",
                &labels[1],
                "--label",
                "wrq.image.job=j",
            ]);
        }
        args.extend(["--", self.dir.path().to_str().unwrap()]);
        self.docker(&args);
        self.docker(&["image", "inspect", "--format", "{{.Id}}", tag])
    }

    fn dangling_job(&self, tag: &str) -> String {
        self.image(tag, "job", "100");
        let id = self.fake.untagged_image(tag, &[]);
        self.record_built(&[&id]);
        id
    }

    fn record_built(&self, ids: &[&str]) {
        let mut attempt = self
            .runner
            .attempt("j")
            .unwrap_or_else(|_| crate::retention_tests::attempt());
        attempt.host = self.runner.config().host.clone();
        attempt.phase = crate::Phase::Ended;
        attempt
            .built_images
            .extend(ids.iter().map(|id| (*id).to_owned()));
        fs::create_dir_all(self.runner.directory("j")).unwrap();
        self.runner.save(&attempt).unwrap();
    }

    fn reassign_tag(&self, tag: &str, image: &str) {
        self.docker(&["tag", image, tag]);
    }

    fn exists(&self, id: &str) -> bool {
        self.fake.docker(&["image", "inspect", id]).code == 0
    }
}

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
    f.runner
        .queue_teardown_images([id.clone(), protected.clone(), retried.clone()].into_iter());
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
    let compose = include_str!("../../../../../docker.compose/runner-image-smoke.yml");
    assert!(compose.contains("BUILD_ID: \"runner-image-smoke-${WRQ_JOB_ID:?"));
    let dockerfile = include_str!("../../../../../docker/runner.Dockerfile");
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

#[test]
fn image_sweep_releases_a_reservation_acquired_after_the_pass_deadline() {
    let f = Fixture::new();
    let id = f.dangling_job("job:old");
    let image = crate::docker::inspect_images(std::slice::from_ref(&id))
        .unwrap()
        .remove(0);
    let before_calls = f.fake.calls();
    let mut after = String::new();
    let mut pass = super::progress::Pass::new(
        &mut after,
        std::time::Instant::now() - std::time::Duration::from_secs(10),
    );
    // Bypass the pre-reservation check: storage consumed the rest of the window.
    let reason = f
        .runner
        .remove_for_sweep(
            &image,
            None,
            None,
            &Arc::default(),
            &mut pass,
            &mut wrq_core::ImageReport::default(),
        )
        .unwrap();
    assert_eq!(reason, Some("scheduled sweep removal limit"));
    assert!(after.is_empty());
    assert_eq!(f.fake.calls(), before_calls);
    f.runner
        .image_claims()
        .ensure_not_sweep_reserved(&id)
        .unwrap();
    f.docker(&["image", "rm", &id]);
}

#[test]
fn image_sweep_releases_the_fence_after_explicit_moby_container_conflicts() {
    let f = Fixture::new();
    let running = f.dangling_job("job:running");
    let stopped = f.dangling_job("job:stopped");
    let running_clone = running.clone();
    let stopped_clone = stopped.clone();
    f.fake.on_call(move |_, op| {
        if op == format!("delete_image {running_clone}") {
            return Some(Err(std::io::Error::other(
                "Error response from daemon: conflict: unable to delete abc (cannot be forced) - image is being used by running container def",
            )));
        }
        if op == format!("delete_image {stopped_clone}") {
            return Some(Err(std::io::Error::other(
                "Error response from daemon: conflict: unable to delete abc (must be forced) - image is being used by stopped container def",
            )));
        }
        None
    });
    f.runner.sweep_images(NOW, &Arc::default()).unwrap();
    f.fake.clear_hook();
    let report = f.runner.image_report().unwrap();
    assert_eq!(report.kept.get("removal refused by the engine"), Some(&2));
    let claims = f.runner.image_claims();
    for id in [&running, &stopped] {
        claims.ensure_not_sweep_reserved(id).unwrap();
        f.docker(&["image", "rm", id]);
    }
}

#[test]
fn image_sweep_lost_removal_reply_blocks_claim_after_runner_reopen() {
    let f = Fixture::new();
    let id = f.dangling_job("old:prepared");
    let other = f.image("new:prepared", "job", "7000000");
    let id_clone = id.clone();
    f.fake.on_call(move |_, op| {
        if op == format!("delete_image {id_clone}") {
            return Some(Err(std::io::Error::other(
                "connection reset after delete dispatch",
            )));
        }
        None
    });
    f.runner
        .sweep_images(NOW, &Arc::new(AtomicBool::new(false)))
        .unwrap();
    f.fake.clear_hook();
    assert!(f.exists(&id), "engine has not finished the delete");
    let preview = f
        .runner
        .preview_job_images(
            NOW,
            None,
            &Arc::new(AtomicBool::new(false)),
            f.runner.configured_sweep_ages(),
        )
        .unwrap();
    assert_eq!(preview.would_remove, 0);
    assert!(preview.text.contains("1: claimed or reserved"));
    let reopened = Runner::open(f.dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let claims = reopened.image_claims();
    assert!(claims.sweep_candidates(&["../invalid".into()]).is_err());
    assert!(claims
        .ready("old", || Ok([("old".into(), id.clone())].into()))
        .is_err());
    assert!(claims
        .ready("other", || Ok([("other".into(), other.clone())].into()))
        .is_ok());
    claims
        .sweep_unclaimed(&id, || panic!("retried an unsettled delete"))
        .unwrap();
    assert!(claims
        .sweep_unclaimed("../invalid", || panic!("deleted a noncanonical ID"))
        .is_err());
    f.docker(&["image", "rm", &id]);
    f.docker(&["image", "rm", &other]);
}

// r[verify cluster.image-sweep]
#[test]
fn remote_sweep_keys_fail_closed_when_absent_unresolved_or_stale() {
    use std::{
        collections::BTreeSet,
        time::{Duration, Instant},
    };
    let f = Fixture::new();
    let max_age = Duration::from_secs(60);
    let now = Instant::now();
    // Before the coordinator sends runner-info, keys are None (fail closed).
    assert_eq!(
        *f.runner.remote_sweep_keys_at(now, max_age).lock().unwrap(),
        None
    );

    let keys: BTreeSet<String> = ["key-a".into()].into();
    f.runner.note_remote_sweep_keys_at(Some(keys.clone()), now);
    assert_eq!(
        *f.runner
            .remote_sweep_keys_at(now + max_age, max_age)
            .lock()
            .unwrap(),
        Some(keys)
    );
    // Past max_age, keys clear back to None (fail closed).
    assert_eq!(
        *f.runner
            .remote_sweep_keys_at(now + max_age + Duration::from_millis(1), max_age)
            .lock()
            .unwrap(),
        None
    );

    // Unresolved coordinator snapshot (None) also fails closed immediately.
    f.runner
        .note_remote_sweep_keys_at(Some(["key-b".into()].into()), now);
    f.runner.note_remote_sweep_keys_at(None, now);
    assert_eq!(
        *f.runner.remote_sweep_keys_at(now, max_age).lock().unwrap(),
        None
    );
}
