use crate::*;

// r[verify jobs.volumes]
#[test]
fn docker_persistent_volume_validation_and_external_only_project() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("true");
    job.volumes.push("cache".into());
    let error = runner
        .start(RunRequest {
            id: "acceptance",
            tree: &dir.path().join("tree"),
            job: &job,
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/source/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap_err();
    assert!(error.to_string().contains("compose volume keys: (none)"));
    let volume = format!(
        "cache-{}",
        runner.config().host.to_lowercase().replace('.', "")
    );
    fs::write(dir.path().join("tree/compose.yml"), format!("services:\n  job:\n    image: alpine:3.20\n    volumes: ['cache:/cache']\nvolumes:\n  cache: {{ external: true, name: '{volume}' }}\n")).unwrap();
    start(&dir, &runner, &job);
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_clean(&runner);
    docker(&["volume", "rm", "wrq-vol-test-cache"]);
}

// r[verify jobs.compose-directory]
// r[verify jobs.outputs]
// r[verify jobs.volumes]
#[test]
fn docker_nested_compose_creates_interpolated_volume_and_copies_working_directory_outputs() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, base_runner, mut job) = fixture("mkdir -p /work; echo report > result");
    let mut cfg = base_runner.config().clone();
    cfg.shared_volumes = vec!["target".into()];
    let runner = Runner::new(dir.path().join("attempts"), cfg).unwrap();
    let volume = format!(
        "demo-target-{}",
        runner.config().host.to_lowercase().replace('.', "")
    );
    let compose_dir = dir.path().join("tree/docker.compose");
    fs::create_dir(&compose_dir).unwrap();
    fs::write(
        compose_dir.join(".env"),
        format!(
            "DEMO_CI_CHECKOUT={}\n",
            volume.strip_prefix("demo-target-").unwrap()
        ),
    )
    .unwrap();
    fs::write(compose_dir.join("ci.yml"), "services:\n  job:\n    extends: {file: base.yml, service: base}\n    volumes: ['target:/cache']\nvolumes:\n  target: {external: true, name: 'demo-target-${DEMO_CI_CHECKOUT:?}'}\n").unwrap();
    fs::write(
        compose_dir.join("base.yml"),
        "services:\n  base:\n    image: alpine:3.20\n    working_dir: /work\n",
    )
    .unwrap();
    job.compose = "docker.compose/ci.yml".into();
    job.outputs.push("result".into());
    job.volumes.push(volume.clone());
    let error = runner
        .start(RunRequest {
            id: "acceptance",
            tree: &dir.path().join("tree"),
            job: &job,
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/source/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap_err();
    assert!(
        error.to_string().contains("compose volume keys: target"),
        "{error}"
    );
    job.volumes = vec!["target".into()];
    start(&dir, &runner, &job);
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_eq!(
        fs::read_to_string(runner.directory("acceptance").join("outputs/result")).unwrap(),
        "report\n"
    );
    let value: serde_json::Value =
        serde_json::from_str(&docker(&["volume", "inspect", &volume])).unwrap();
    assert_eq!(value[0]["Name"], volume);
    assert_eq!(value[0]["Labels"]["wrq.persistent"], "true");
    assert_clean(&runner);
    docker(&["volume", "rm", &volume]);
}

// r[verify jobs.env-scope]
// r[verify jobs.env-redaction]
#[test]
fn docker_job_environment_survives_restart_and_stays_with_its_job() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, base_runner, mut job) = fixture(
        "test \"$TOKEN\" = private-token && test \"$RUN\" = acceptance || exit 1; while :; do sleep 1; done",
    );
    let mut cfg = base_runner.config().clone();
    cfg.shared_volumes = vec!["cache".into()];
    let runner = Runner::new(dir.path().join("attempts"), cfg).unwrap();
    let volume = format!(
        "env-{}",
        runner.config().host.to_lowercase().replace('.', "")
    );
    let declaration = format!(
        "[jobs.env]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='32m'\ntimeout='30s'\n[jobs.env.env]\nTOKEN='private-token'\nRUN='${{WRQ_JOB_ID}}'\nCACHE='{volume}'\n"
    );
    job.env = JobFile::parse(&declaration)
        .unwrap()
        .job("env")
        .unwrap()
        .env
        .clone();
    job.volumes = vec!["cache".into()];
    fs::write(dir.path().join("tree/compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    environment:\n      TOKEN: ${TOKEN:?}\n      RUN: ${RUN:?}\n    volumes: ['cache:/cache']\nvolumes:\n  cache: {external: true, name: '${CACHE:?}'}\n").unwrap();
    start(&dir, &runner, &job);
    let saved = runner.attempt("acceptance").unwrap();
    assert_eq!(saved.env.values().get("TOKEN").unwrap(), "private-token");
    assert_eq!(saved.env.values().get("RUN").unwrap(), "acceptance");
    assert!(!format!("{saved:?}").contains("private-token"));
    fs::write(
        dir.path().join("tree/.wrq.toml"),
        declaration.replace("private-token", "changed-token"),
    )
    .unwrap();
    let recovered = Runner::new(dir.path().join("attempts"), runner.config().clone()).unwrap();
    assert_eq!(recovered.attempt("acceptance").unwrap().env, saved.env);
    cancel_patiently(&recovered, "acceptance");
    assert_eq!(finish(&recovered).outcome, Some(Outcome::Cancelled));
    assert_clean(&recovered);
    docker(&["volume", "rm", &volume]);

    // A second declaration without env cannot use the previous job's required values.
    job.env = wrq_core::JobEnv::default();
    let other = recovered
        .start(RunRequest {
            id: "other",
            tree: &dir.path().join("tree"),
            job: &job,
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/source/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    assert_eq!(other.phase, Phase::Ended);
    assert!(matches!(other.outcome, Some(Outcome::Error(_))));
    assert_eq!(std::env::var_os("TOKEN"), None);
}

// r[verify jobs.env-redaction]
#[test]
fn docker_compose_failure_keeps_environment_values_out_of_the_outcome() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("true");
    let text = "[jobs.env]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='32m'\ntimeout='30s'\nenv={TOKEN='private-token'}\n";
    job.env = JobFile::parse(text)
        .unwrap()
        .job("env")
        .unwrap()
        .env
        .clone();
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: '${MISSING:?private-token}'\n",
    )
    .unwrap();
    start(&dir, &runner, &job);
    let attempt = finish(&runner);
    let Some(Outcome::Error(message)) = attempt.outcome else {
        panic!("expected Compose failure")
    };
    assert!(message.contains("TOKEN"), "{message}");
    assert!(!message.contains("private-token"), "{message}");
    assert_eq!(
        runner.logs("acceptance").unwrap(),
        [] as [wrq_runner::LogLine; 0]
    );
    assert_clean(&runner);
}

// r[verify jobs.env-redaction]
#[test]
fn docker_volume_failure_keeps_resolved_environment_values_out_of_the_outcome() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, base_runner, mut job) = fixture("true");
    let mut cfg = base_runner.config().clone();
    cfg.shared_volumes = vec!["cache".into()];
    let runner = Runner::new(dir.path().join("attempts"), cfg).unwrap();
    let text = "[jobs.env]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='32m'\ntimeout='30s'\nenv={CACHE='private-token/invalid'}\n";
    job.env = JobFile::parse(text)
        .unwrap()
        .job("env")
        .unwrap()
        .env
        .clone();
    job.volumes = vec!["cache".into()];
    fs::write(dir.path().join("tree/compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    volumes: ['cache:/cache']\nvolumes:\n  cache: {external: true, name: '${CACHE:?}'}\n").unwrap();
    start(&dir, &runner, &job);
    let attempt = finish(&runner);
    let Some(Outcome::Error(message)) = attempt.outcome else {
        panic!("expected volume failure")
    };
    assert!(message.contains("volume create"), "{message}");
    assert!(message.contains("CACHE"), "{message}");
    assert!(!message.contains("private-token"), "{message}");
    assert_clean(&runner);
}

#[test]
fn docker_long_lines_preserve_payload_and_following_lines() {
    let _docker = wrq_runner::MockEngine::install();
    let literal = "2026-11-14T12:00:00.123456789Z ";
    let (x, y) = ("x".repeat(40000), "y".repeat(50000));
    let script =
        format!("printf '{x}{literal}\\nnext\\n'; printf '{y}{literal}\\nerror-next\\n' >&2");
    let (dir, runner, job) = fixture(&script);
    start(&dir, &runner, &job);
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    let log = runner.logs("acceptance").unwrap();
    let stdout: Vec<_> = log
        .iter()
        .filter(|l| l.stream == wrq_runner::Stream::Stdout)
        .map(|l| l.text.as_str())
        .collect();
    let stderr: Vec<_> = log
        .iter()
        .filter(|l| l.stream == wrq_runner::Stream::Stderr)
        .map(|l| l.text.as_str())
        .collect();
    let expected_out = format!("{}{literal}", "x".repeat(40000));
    let expected_err = format!("{}{literal}", "y".repeat(50000));
    assert_eq!(
        stdout.iter().map(|s| s.len()).collect::<Vec<_>>(),
        [expected_out.len(), 4]
    );
    assert_eq!(
        stderr.iter().map(|s| s.len()).collect::<Vec<_>>(),
        [expected_err.len(), 10]
    );
    assert_eq!(stdout, [expected_out.as_str(), "next"]);
    assert_eq!(stderr, [expected_err.as_str(), "error-next"]);
    assert_clean(&runner);
}
