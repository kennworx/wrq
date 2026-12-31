// r[verify jobs.tools-volume]
#[test]
fn tools_volume_survives_a_container_job() {
    use crate::{RunRequest, Runner, RunnerConfig};
    use std::fs;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine\n    command: [sleep, '300']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.j]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='1g'\ntimeout='1m'\ntools=true\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let mut plain = file.job("j").unwrap().clone();
    plain.tools = false;
    runner
        .start(RunRequest {
            id: "plain",
            tree: &tree,
            job: &plain,
            cpu_ids: &[0],
            args: &[],
            project: "p",
            worktree: "/p",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    runner.cancel("plain").unwrap();
    assert!(!fake
        .docker(&["volume", "ls", "--quiet"])
        .text()
        .lines()
        .any(|name| name == "wrq-tools"));
    runner
        .start(RunRequest {
            id: "j",
            tree: &tree,
            job: file.job("j").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "p",
            worktree: "/p",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    runner.cancel("j").unwrap();
    runner.maintain().unwrap();
    let info = fake.docker(&["volume", "inspect", "wrq-tools"]);
    assert_eq!(info.code, 0);
    assert!(info.text().contains("wrq.persistent"));
    let before = info.text();
    runner
        .start(RunRequest {
            id: "again",
            tree: &tree,
            job: file.job("j").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "p",
            worktree: "/p",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    runner.cancel("again").unwrap();
    assert_eq!(
        fake.docker(&["volume", "inspect", "wrq-tools"]).text(),
        before
    );
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
fn tools_override_passes_fake_compose_config_after_stamp() {
    use std::path::Path;
    use wrq_core::{compose_override, Compose, JobFile, OverrideRequest};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let base = "services:\n  job:\n    image: alpine\n";
    let path = dir.path().join("compose.yml");
    let override_path = dir.path().join("override.yml");
    std::fs::write(&path, base).unwrap();
    let compose = Compose::load(dir.path(), Path::new("compose.yml"), &|_| {
        Ok(base.to_owned())
    })
    .unwrap();
    let jobs = JobFile::parse("[jobs.j]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='1g'\ntimeout='1m'\ntools=true\n").unwrap();
    let doc = compose_override(&OverrideRequest {
        job: jobs.job("j").unwrap(),
        compose: &compose,
        job_id: "j",
        project_name: "wrq-j",
        host: "h",
        cpu_ids: &[0],
        args: &[],
        tests_pool: None,
    })
    .unwrap();
    let mut value: serde_norway::Value = serde_norway::from_str(&doc.to_yaml().unwrap()).unwrap();
    crate::runner::stamp(
        &mut value,
        wrq_core::UnixMillis::from_millis(1),
        "wrq-j",
        "instance",
        &[],
    );
    assert_eq!(value["volumes"]["wrq-tools"]["name"], "wrq-tools");
    assert!(value["volumes"]["wrq-tools"].get("labels").is_none());
    std::fs::write(&override_path, serde_norway::to_string(&value).unwrap()).unwrap();
    let reply = fake.docker(&[
        "compose",
        "--project-name",
        "p",
        "--file",
        path.to_str().unwrap(),
        "--file",
        override_path.to_str().unwrap(),
        "config",
        "--format",
        "json",
    ]);
    assert_eq!(reply.code, 0, "{}", reply.stderr);
}

// r[verify jobs.resource-labels]
#[test]
fn the_runner_override_labels_job_resources_with_the_scheme() {
    use crate::runner::stamp;
    use std::path::Path;
    use wrq_core::{compose_override, Compose, JobFile, OverrideRequest};

    let text = "services:\n  job:\n    build: .\n    volumes: ['scratch:/scratch', '/anon']\nvolumes:\n  scratch: {}\n";
    let compose = Compose::load(Path::new("/tree"), Path::new("c.yml"), &|_| {
        Ok(text.to_owned())
    })
    .unwrap();
    let file = JobFile::parse("[jobs.j]\nkind='container'\ncompose='c.yml'\nservice='job'\ncpus=1\nmemory='1g'\ntimeout='1m'\n").unwrap();
    let doc = compose_override(&OverrideRequest {
        job: file.job("j").unwrap(),
        compose: &compose,
        job_id: "j1",
        project_name: "wrq-j1",
        host: "h",
        cpu_ids: &[0],
        args: &[],
        tests_pool: None,
    })
    .unwrap();
    let mut yaml: serde_norway::Value = serde_norway::from_str(&doc.to_yaml().unwrap()).unwrap();
    stamp(
        &mut yaml,
        wrq_core::UnixMillis::from_millis(1234),
        "wrq-x-j1",
        "0123456789abcdef",
        &[
            ("wrq.kind", "quint"),
            ("wrq.name", "j"),
            ("wrq.source", "demo"),
        ],
    );
    let doc = serde_json::to_value(yaml).unwrap();
    let scheme = serde_json::json!({
        "wrq.managed": "true", "wrq.component": "job", "wrq.created": "1234",
        "wrq.job": "j1", "wrq.host": "h", "wrq.runner": "0123456789abcdef"
    });
    // A container says what it is; the networks and volumes carry only the job's id.
    assert_eq!(
        doc["services"]["job"]["labels"],
        serde_json::json!({
            "wrq.managed": "true", "wrq.component": "job", "wrq.created": "1234",
            "wrq.job": "j1", "wrq.host": "h", "wrq.runner": "0123456789abcdef",
            "wrq.kind": "quint", "wrq.name": "j", "wrq.source": "demo"
        })
    );
    for labels in [
        &doc["networks"]["default"]["labels"],
        &doc["volumes"]["scratch"]["labels"],
        &doc["volumes"]["wrq-anon-job-0"]["labels"],
    ] {
        assert_eq!(labels, &scheme);
    }
    let image = &doc["services"]["job"]["build"]["labels"];
    for (key, value) in [
        ("wrq.managed", "true"),
        ("wrq.component", "job"),
        ("wrq.created", "1234"),
        ("wrq.image.job", "j1"),
        ("wrq.image.host", "h"),
        ("wrq.image.runner", "0123456789abcdef"),
    ] {
        assert_eq!(image[key], value, "{key}");
    }
}

#[test]
fn persistent_volume_name_sanitizes_and_falls_back() {
    assert_eq!(
        crate::runner::persistent_volume_name("wrq", "pnpm-store"),
        "wrq-vol-wrq-pnpm-store"
    );
    assert_eq!(
        crate::runner::persistent_volume_name("Team/Demo", "Cache_1"),
        "wrq-vol-team-demo-cache_1"
    );
    assert_eq!(
        crate::runner::persistent_volume_name("///", "pnpm-store"),
        "wrq-vol-default-pnpm-store"
    );
}
