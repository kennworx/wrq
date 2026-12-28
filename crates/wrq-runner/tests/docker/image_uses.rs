#[test]
fn image_uses_records_direct_compose_inputs_under_the_originating_job() {
    let fake = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("exit 0");
    let tree = dir.path().join("tree");
    let base = "ruex-ci:1.99.1-22-amd64";
    let sidecar = "localhost/sidecar:1";
    fake.image(base, &tree);
    fake.image(sidecar, &tree);
    fs::write(tree.join("Dockerfile"), format!("FROM {base}\n")).unwrap();
    fs::write(tree.join("compose.yml"), format!("services:\n  job:\n    build: .\n    image: localhost/acceptance:latest\n    depends_on: [db, other]\n  db:\n    image: {sidecar}\n    command: ['true']\n  other:\n    build: .\n    command: ['true']\n")).unwrap();
    let reference_id = |tag| docker(&["image", "inspect", "--format", "{{.Id}}", tag]);
    let base_id = reference_id(base);
    let sidecar_id = reference_id(sidecar);
    observe_compose_inputs(&runner, &tree, &job);
    start(&dir, &runner, &job);
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    let db = rusqlite::Connection::open(dir.path().join("attempts/image-uses.sqlite")).unwrap();
    let mut stmt = db.prepare("SELECT image_id,tag,role FROM image_uses WHERE project='test' AND job='origin' AND attempt='acceptance' AND build_key IS NULL AND first_ms > 0 AND first_ms <= last_ms ORDER BY tag").unwrap();
    let rows: Vec<(String, String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        rows,
        vec![
            (sidecar_id, sidecar.into(), "base".into()),
            (base_id, base.into(), "base".into()),
        ]
    );
    for tag in [base, sidecar] {
        assert_eq!(fake.docker(&["image", "rm", tag]).code, 0);
    }
}

fn observe_compose_inputs(runner: &Runner, tree: &Path, job: &wrq_core::ContainerJob) {
    runner.observe_attempt_images(
        "origin",
        "acceptance",
        "test",
        tree,
        wrq_runner::ImageUseSource::Compose(job, None, true),
    );
}

#[test]
fn image_uses_does_not_treat_the_created_container_as_a_build_receipt() {
    let fake = wrq_runner::MockEngine::install();
    let (dir, plain, job) = fixture("exit 0");
    let runner = Runner::open_combined(dir.path(), plain.config().clone()).unwrap();
    let tree = dir.path().join("tree");
    let shared = "shared:base";
    fake.image(shared, &tree);
    let shared_id = docker(&["image", "inspect", "--format", "{{.Id}}", shared]);
    fs::write(tree.join("Dockerfile"), format!("FROM {shared}\n")).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    build: .\n    image: localhost/acceptance:latest\n",
    )
    .unwrap();
    fake.on_compose(move |engine, args| {
        let joined = args.join(" ");
        if joined.ends_with(" create --build job") {
            let reply = engine.docker(&["tag", shared, "localhost/acceptance:latest"]);
            if reply.code != 0 {
                return Some(Err(std::io::Error::other(reply.stderr)));
            }
            engine.clear_compose_hook();
            let rewritten: Vec<String> = args
                .iter()
                .map(|a| {
                    if a == "--build" {
                        "--no-build".to_owned()
                    } else {
                        a.clone()
                    }
                })
                .collect();
            let refs: Vec<&str> = if rewritten.first().map(String::as_str) == Some("compose") {
                rewritten.iter().map(String::as_str).collect()
            } else {
                std::iter::once("compose")
                    .chain(rewritten.iter().map(String::as_str))
                    .collect()
            };
            let reply = engine.docker(&refs);
            if reply.code != 0 {
                return Some(Err(std::io::Error::other(reply.stderr)));
            }
            return Some(Ok(std::process::Command::new("true").output().unwrap()));
        }
        None
    });
    observe_compose_inputs(&runner, &tree, &job);
    start(&dir, &runner, &job);
    let started = runner.attempt("acceptance").unwrap();
    assert_eq!(started.built_images, [shared_id.clone()]);
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_eq!(exact_use(dir.path(), &shared_id), None);
    assert_image_use_unknown(&runner);
    let db = rusqlite::Connection::open(dir.path().join("attempts/image-uses.sqlite")).unwrap();
    let built: u32 = db
        .query_row(
            "SELECT count(*) FROM image_uses WHERE role='built'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        built, 0,
        "the container consumes the shared image, not a build output"
    );
}
