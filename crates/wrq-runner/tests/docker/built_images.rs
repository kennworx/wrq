#[test]
fn docker_placement_prepare_refuses_a_create_without_a_main_container() {
    let fake = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("exit 0");
    let tree = dir.path().join("tree");
    fake.on_compose(|_engine, args| {
        if args
            .join(" ")
            .ends_with(" create --no-build --pull never job")
        {
            return Some(Ok(std::process::Command::new("true").output().unwrap()));
        }
        None
    });
    let attempt = runner
        .prepare_placement(
            RunRequest {
                id: "no-main",
                tree: &tree,
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/source/test",
                owner: None,
                tests_pool: None,
            },
            253_402_300_799_999,
        )
        .unwrap();
    assert!(
        matches!(attempt.outcome, Some(Outcome::Error(message)) if message.contains("main container missing after placement preparation"))
    );
    assert!(runner.resources("no-main").unwrap().is_empty());
}

#[test]
fn docker_built_image_with_another_tag_survives_recovery_until_unshared() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("sleep 60");
    let image = format!(
        "wrq-image-{}:latest",
        runner.config().host.to_lowercase().replace('.', "")
    );
    let alias = format!(
        "wrq-alias-{}:latest",
        runner.config().host.to_lowercase().replace('.', "")
    );
    fs::write(
        dir.path().join("tree/Dockerfile"),
        "FROM alpine:3.20\nRUN echo tagged > /built\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tree/compose.yml"),
        format!("services:\n  job:\n    image: {image}\n    build: .\n    working_dir: /work\n"),
    )
    .unwrap();
    start(&dir, &runner, &job);
    let id = docker(&["image", "inspect", "--format", "{{.Id}}", &image]);
    docker(&["tag", &image, &alias]);
    let ended = cancel_patiently(&runner, "acceptance");
    assert_eq!(ended.outcome, Some(Outcome::Cancelled));
    assert!(ended.cleaned);
    assert!(ended.built_images.contains(&id));
    let mut config = runner.config().clone();
    config.orphan_grace = Duration::ZERO;
    let restarted = Runner::new(dir.path().join("attempts"), config).unwrap();
    assert!(restarted
        .attempt("acceptance")
        .unwrap()
        .built_images
        .contains(&id));
    assert_ne!(docker(&["image", "inspect", &alias]), "");
    docker(&["image", "rm", &alias]);
    restarted.maintain().unwrap();
    assert_eq!(
        restarted.attempt("acceptance").unwrap().built_images,
        Vec::<String>::new()
    );
    assert_eq!(docker(&["image", "ls", "--quiet", &image]), "");
}

#[test]
fn docker_built_images_are_removed_after_each_ending() {
    let _docker = wrq_runner::MockEngine::install();
    for (script, ending) in [
        ("exit 0", "passed"),
        ("exit 23", "failed"),
        ("sleep 60", "cancelled"),
        ("sleep 60", "timeout"),
        ("sleep 60", "restart"),
    ] {
        let (dir, runner, mut job) = fixture(script);
        let image = format!(
            "wrq-image-{}:latest",
            runner.config().host.to_lowercase().replace('.', "")
        );
        fs::write(
            dir.path().join("tree/Dockerfile"),
            "FROM alpine:3.20\nRUN echo built > /built\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("tree/compose.yml"),
            format!(
                "services:\n  job:\n    image: {image}\n    build: .\n    working_dir: /work\n"
            ),
        )
        .unwrap();
        if ending == "timeout" {
            job.timeout = Duration::from_millis(1);
        }
        start(&dir, &runner, &job);
        assert_ne!(
            docker(&["image", "ls", "--quiet", &image]),
            "",
            "image was not built for {ending}: {:?}",
            runner.attempt("acceptance").unwrap().outcome
        );
        let ended = match ending {
            "cancelled" => cancel_patiently(&runner, "acceptance"),
            "restart" => {
                edit_state(&runner, |s| s["boot_id"] = "previous-boot".into());
                Runner::new(dir.path().join("attempts"), runner.config().clone())
                    .unwrap()
                    .attempt("acceptance")
                    .unwrap()
            }
            _ => finish(&runner),
        };
        assert_eq!(
            ended.outcome,
            Some(match ending {
                "passed" => Outcome::Passed,
                "failed" => Outcome::Failed(23),
                "cancelled" => Outcome::Cancelled,
                "timeout" => Outcome::Timeout,
                _ => Outcome::Error("interrupted by a host restart".into()),
            })
        );
        assert!(ended.cleaned);
        assert_eq!(docker(&["image", "ls", "--quiet", &image]), "", "{ending}");
        assert_ne!(docker(&["image", "ls", "--quiet", "alpine:3.20"]), "");
    }
}

#[test]
fn docker_built_image_in_use_survives_cleanup_and_is_swept_later() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("sleep 60");
    let image = format!(
        "wrq-image-{}:latest",
        runner.config().host.to_lowercase().replace('.', "")
    );
    fs::write(
        dir.path().join("tree/Dockerfile"),
        "FROM alpine:3.20\nRUN echo shared > /built\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tree/compose.yml"),
        format!("services:\n  job:\n    image: {image}\n    build: .\n    working_dir: /work\n"),
    )
    .unwrap();
    start(&dir, &runner, &job);
    let foreign = docker(&[
        "create",
        "--label",
        "wrq.managed=true",
        "--label",
        "wrq.component=test",
        &image,
        "true",
    ]);
    let derived = docker(&["commit", &foreign]);
    let id = runner.resources("acceptance").unwrap().remove(0);
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while docker(&["inspect", "--format", "{{.State.Running}}", &id]) != "true" {
        assert!(
            std::time::Instant::now() < deadline,
            "{}",
            docker(&["inspect", &id])
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(30));
    }
    assert_eq!(
        cancel_patiently(&runner, "acceptance").outcome,
        Some(Outcome::Cancelled)
    );
    assert_ne!(docker(&["image", "ls", "--quiet", &image]), "");
    docker(&["rm", &foreign]);
    let mut config = runner.config().clone();
    config.orphan_grace = Duration::ZERO;
    let restarted = Runner::new(dir.path().join("attempts"), config).unwrap();
    assert_ne!(docker(&["image", "inspect", &derived]), "");
    assert_ne!(docker(&["image", "ls", "--quiet", "alpine:3.20"]), "");
    docker(&["image", "rm", &derived]);
    restarted.maintain().unwrap();
    assert_eq!(docker(&["image", "ls", "--quiet", &image]), "");
}

#[test]
fn docker_unrecorded_built_image_is_reported_ambiguous() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("sleep 60");
    let image = format!(
        "wrq-image-{}:latest",
        runner.config().host.to_lowercase().replace('.', "")
    );
    fs::write(
        dir.path().join("tree/Dockerfile"),
        "FROM alpine:3.20\nRUN echo ambiguous > /built\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("tree/compose.yml"),
        format!("services:\n  job:\n    image: {image}\n    build: .\n    working_dir: /work\n"),
    )
    .unwrap();
    start(&dir, &runner, &job);
    let id = docker(&["image", "inspect", "--format", "{{.Id}}", &image]);
    edit_state(&runner, |state| {
        state["built_images"] = serde_json::json!([]);
    });
    cancel_patiently(&runner, "acceptance");
    let mut config = runner.config().clone();
    config.orphan_grace = Duration::ZERO;
    let _restarted = Runner::new(dir.path().join("attempts"), config).unwrap();
    assert_ne!(docker(&["image", "inspect", &id]), "");
    let record = fs::read_to_string(dir.path().join("attempts/sweep.log")).unwrap();
    assert!(record.contains(&format!(
        "image {id} for job acceptance: ambiguous, left in place"
    )));
    docker(&["image", "rm", &id]);
}
