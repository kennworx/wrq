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

// r[verify cluster.image-preview]
// r[verify cluster.image-sweep]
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
