// r[verify jobs.image-alias]
#[test]
fn a_workflow_naming_the_alias_runs_the_newly_built_version() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let builds = wrq_runner::Builds::new(dir.path(), "runner", 16 * 1024);
    let second = wrq_runner::Builds::new(&dir.path().join("second"), "second", 16 * 1024);
    let reopened = wrq_runner::Builds::new(dir.path(), "runner", 16 * 1024);
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    let name = "a".repeat(245);
    let declaration = named_submission("alias", None)
        .job_file
        .replace("'checker'", &format!("'{name}'"))
        .replace("[images.checker]", &format!("[images.{name}]"));
    let file = JobFile::parse(&declaration).unwrap();
    let alias = &format!("localhost/{name}:current");
    let inspect = |name: &str| {
        let result = fake.docker(&["image", "inspect", name]);
        assert_eq!(result.code, 0, "{name}");
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap()[0]["Id"].clone()
    };
    fake.image(alias, &tree);
    let manual = inspect(alias);
    let mut versions: Vec<String> = Vec::new();
    for (index, (base, project)) in [
        ("3.18", "forge.example/team-a/checker"),
        ("3.19", "forge.example/team-a/checker"),
        ("3.20", "forge.example/team-a/checker"),
        ("3.21", "forge.example/team-b/checker"),
        ("3.22", "forge.example/team-a/checker"),
        ("3.23", "forge.example/team-a/checker"),
    ]
    .into_iter()
    .enumerate()
    {
        let recipe = tree.join("Checker.Dockerfile");
        fs::write(&recipe, format!("FROM alpine:{base}\n")).unwrap();
        let mut inputs = wrq_runner::BuildInputs::declared(&tree, file.job("gate").unwrap())
            .unwrap()
            .unwrap();
        inputs.set_alias_project(project);
        if index == 4 {
            let root = tree.to_str().unwrap();
            fs::copy(&recipe, tree.join("Dockerfile")).unwrap();
            let args = [
                "build",
                "--tag",
                alias,
                "--label",
                "wrq.managed=true",
                "--",
                root,
            ];
            assert_eq!(fake.docker(&["image", "rm", alias]).code, 0);
            assert_eq!(fake.docker(&args).code, 0);
        }
        let before = (index >= 4).then(|| inspect(alias));
        let publisher = match index {
            2 => &reopened,
            5 => &second,
            _ => &builds,
        };
        let held = (index == 2).then(|| {
            let lock = fs::File::open(dir.path().join("alias-publisher.lock")).unwrap();
            lock.lock().unwrap();
            lock
        });
        let build = publisher
            .request(&inputs, &wrq_core::BuildQuota::default())
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        if held.is_some() {
            while fake
                .docker(&["image", "inspect", &inputs.image("test")])
                .code
                != 0
            {
                assert!(Instant::now() < deadline);
            }
            assert!(build.result().is_none());
            assert_eq!(inspect(alias), inspect(&versions[1]));
            drop(held);
        }
        loop {
            if let Some(result) = build.result() {
                result.unwrap();
                break;
            }
            assert!(Instant::now() < deadline);
            wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
        }
        let version = inputs.image("test");
        let log = publisher.log(&inputs).unwrap();
        match index {
            0 => {
                assert_eq!(inspect(alias), manual, "manual alias must not move");
                assert!(log.contains("no recorded project"), "{log}");
                assert_eq!(fake.docker(&["image", "rm", alias]).code, 0);
            }
            1 | 2 => {
                assert_eq!(inspect(alias), inspect(&version));
                let reply = fake.docker(&["image", "inspect", alias]);
                let inspected: serde_json::Value = serde_json::from_slice(&reply.stdout).unwrap();
                assert_eq!(
                    inspected[0]["Config"]["Labels"]["wrq.alias.project"],
                    "forge.example/team-a/checker"
                );
                assert!(!log.contains("could not publish"), "{log}");
            }
            3 => {
                assert_eq!(inspect(alias), inspect(&versions[2]));
                assert!(
                    log.contains("belongs to \"forge.example/team-a/checker\""),
                    "{log}"
                );
                assert_workflow_uses_alias(&fake, &tree, alias, &inspect(&versions[2]));
            }
            4 => {
                assert_eq!(inspect(alias), before.unwrap());
                assert!(log.contains("no recorded project"), "{log}");
                assert_eq!(fake.docker(&["image", "rm", alias]).code, 0);
                assert_eq!(fake.docker(&["tag", &versions[2], alias]).code, 0);
            }
            _ => {
                assert_eq!(inspect(alias), before.unwrap());
                assert!(
                    log.contains("one alias-publishing runner per Docker engine"),
                    "{log}"
                );
                assert!(
                    log.contains("docker volume rm wrq-base-image-alias-publisher"),
                    "{log}"
                );
            }
        }
        assert_eq!(fake.docker(&["image", "inspect", &version]).code, 0);
        versions.push(version);
    }
    assert!(!fake.calls().iter().any(|call| call.starts_with("create ")));
    assert_eq!(fake.docker(&["image", "rm", alias]).code, 0);
    assert_eq!(
        fake.docker(&["volume", "rm", "wrq-base-image-alias-publisher"])
            .code,
        0
    );
    for version in versions {
        assert_eq!(fake.docker(&["image", "rm", &version]).code, 0);
    }
}

fn assert_workflow_uses_alias(
    fake: &wrq_runner::MockEngine,
    tree: &Path,
    alias: &str,
    expected: &serde_json::Value,
) {
    // Model the workflow's job container: resolve the alias before running its command.
    let compose = tree.join("workflow.yml");
    fs::write(
        &compose,
        format!("services: {{job: {{image: '{alias}', command: ['true']}}}}\n"),
    )
    .unwrap();
    let path = compose.to_str().unwrap();
    let call = |args: &[&str]| {
        let prefix = ["compose", "--project-name", "workflow", "--file", path];
        fake.docker(&[prefix.as_slice(), args].concat())
    };
    for action in ["create", "start"] {
        assert_eq!(call(&[action, "job"]).code, 0, "{action}");
    }
    let result = fake.docker(&["container", "inspect", "workflow-job-1"]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    let workflow: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(&workflow[0]["Image"], expected);
    assert_eq!(workflow[0]["State"]["ExitCode"], 0);
    assert_eq!(call(&["down"]).code, 0);
}
