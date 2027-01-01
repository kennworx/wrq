use crate::*;

#[test]
fn docker_orphans_grace_and_retention() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("true");
    let host = format!("wrq.host={}", runner.config().host);
    let own = format!("wrq.runner={}", runner.instance());
    let name = format!(
        "orphan-{}",
        runner.config().host.to_lowercase().replace('.', "")
    );
    for kind in ["network", "volume"] {
        docker(&[
            kind,
            "create",
            "--label",
            &host,
            "--label",
            &own,
            "--label",
            "wrq.job=unknown",
            "--label",
            "wrq.created=1",
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.component=test",
            &name,
        ]);
    }
    let orphan = docker(&[
        "create",
        "--label",
        &host,
        "--label",
        &own,
        "--label",
        "wrq.job=unknown",
        "--label",
        "wrq.created=1",
        "--label",
        "wrq.managed=true",
        "--label",
        "wrq.component=test",
        "alpine:3.20",
        "true",
    ]);
    let foreign = docker(&[
        "create",
        "--label",
        "wrq.managed=true",
        "--label",
        "wrq.component=test",
        "alpine:3.20",
        "true",
    ]);
    let interrupted = dir.path().join("attempts/interrupted-preparation");
    fs::create_dir(&interrupted).unwrap();
    runner.maintain().unwrap();
    assert!(dir
        .path()
        .join("attempts/interrupted-preparation.unreadable")
        .is_dir());
    runner.maintain().unwrap();
    assert_eq!(
        docker(&[
            "container",
            "ls",
            "--all",
            "--quiet",
            "--filter",
            &format!("id={orphan}")
        ]),
        ""
    );
    assert_ne!(docker(&["inspect", &foreign]), "");
    docker(&["rm", &foreign]);
    start(&dir, &runner, &job);
    finish(&runner);
    let mut config = runner.config().clone();
    config.retention_age = Duration::ZERO;
    let retained = Runner::new(dir.path().join("attempts"), config).unwrap();
    assert!(retained.directory("acceptance").exists());
}

// r[verify jobs.orphan-scope]
#[test]
fn docker_sweep_preserves_coordinator_live_attempt_without_local_state() {
    let _docker = wrq_runner::MockEngine::install();
    let (_first_dir, first_runner, _) = fixture("true");
    let (_dir, runner, _) = fixture("true");
    let host = format!("wrq.host={}", runner.config().host);
    let own = format!("wrq.runner={}", runner.instance());
    let first_host = format!("wrq.host={}", first_runner.config().host);
    let first_own = format!("wrq.runner={}", first_runner.instance());
    let live = docker(&[
        "create",
        "--label",
        &host,
        "--label",
        &own,
        "--label",
        "wrq.job=live",
        "--label",
        "wrq.created=1",
        "--label",
        "wrq.managed=true",
        "--label",
        "wrq.component=test",
        "alpine:3.20",
        "true",
    ]);
    let owner = docker(&[
        "create",
        "--label",
        &host,
        "--label",
        &own,
        "--label",
        "wrq.managed=true",
        "--label",
        "wrq.component=test",
        "alpine:3.20",
        "true",
    ]);
    let other_host = docker(&[
        "create",
        "--label",
        &first_host,
        "--label",
        &first_own,
        "--label",
        "wrq.job=unknown",
        "--label",
        "wrq.created=1",
        "--label",
        "wrq.managed=true",
        "--label",
        "wrq.component=test",
        "alpine:3.20",
        "true",
    ]);
    let unknown = docker(&[
        "create",
        "--label",
        &host,
        "--label",
        &own,
        "--label",
        "wrq.job=unknown",
        "--label",
        "wrq.created=1",
        "--label",
        "wrq.managed=true",
        "--label",
        "wrq.component=test",
        "alpine:3.20",
        "true",
    ]);
    let name = format!("sweep-{}", runner.config().host);
    for kind in ["network", "volume"] {
        docker(&[
            kind,
            "create",
            "--label",
            &host,
            "--label",
            &own,
            "--label",
            "wrq.job=unknown",
            "--label",
            "wrq.created=1",
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.component=test",
            &name,
        ]);
    }
    let empty = std::collections::BTreeSet::new();
    runner
        .retention_store()
        .unwrap()
        .save_retention(&empty, &["live".into()].into(), &empty, None)
        .unwrap();
    runner.maintain().unwrap();
    let remaining = docker(&[
        "container",
        "ls",
        "--all",
        "--quiet",
        "--filter",
        &format!("id={live}"),
    ]);
    let owner_remaining = docker(&[
        "container",
        "ls",
        "--all",
        "--quiet",
        "--filter",
        &format!("id={owner}"),
    ]);
    let other_remaining = docker(&[
        "container",
        "ls",
        "--all",
        "--quiet",
        "--filter",
        &format!("id={other_host}"),
    ]);
    let unknown_remaining = docker(&[
        "container",
        "ls",
        "--all",
        "--quiet",
        "--filter",
        &format!("id={unknown}"),
    ]);
    let leftovers: Vec<_> = ["network", "volume"]
        .iter()
        .map(|kind| docker(&[kind, "ls", "--quiet", "--filter", &format!("name={name}")]))
        .collect();
    if !remaining.is_empty() {
        docker(&["rm", &live]);
    }
    if !owner_remaining.is_empty() {
        docker(&["rm", &owner]);
    }
    if !other_remaining.is_empty() {
        docker(&["rm", &other_host]);
    }
    if !unknown_remaining.is_empty() {
        docker(&["rm", &unknown]);
    }
    for (kind, leftover) in ["network", "volume"].iter().zip(&leftovers) {
        if !leftover.is_empty() {
            docker(&[kind, "rm", &name]);
        }
    }
    assert!(
        !remaining.is_empty(),
        "coordinator's live attempt must be protected"
    );
    assert!(
        !owner_remaining.is_empty(),
        "runner service must be protected"
    );
    assert!(!other_remaining.is_empty(), "other host must be protected");
    assert!(unknown_remaining.is_empty());
    assert!(leftovers.iter().all(String::is_empty));
}

#[test]
fn docker_sweep_removes_attempt_retired_by_coordinator() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("sleep 300");
    start(&dir, &runner, &job);
    assert!(!runner.resources("acceptance").unwrap().is_empty());
    let empty = std::collections::BTreeSet::new();
    runner
        .retention_store()
        .unwrap()
        .save_retention(&empty, &empty, &["acceptance".into()].into(), None)
        .unwrap();
    let mut config = runner.config().clone();
    config.orphan_grace = Duration::ZERO;
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
    let remaining = runner.resources("acceptance").unwrap();
    if !remaining.is_empty() {
        cancel_patiently(&runner, "acceptance");
    }
    assert!(
        remaining.is_empty(),
        "retired attempt resources must be removed"
    );
}

#[test]
fn docker_single_attempt_overrides_restart_replication_and_persistent_labels() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("exit 7");
    let volume = format!(
        "cache-{}",
        runner.config().host.to_lowercase().replace('.', "")
    );
    fs::write(dir.path().join("tree/compose.yml"), format!("services:\n  job:\n    image: alpine:3.20\n    restart: always\n    deploy:\n      replicas: 2\n      restart_policy: {{ condition: any }}\n    volumes: ['{volume}:/cache']\nvolumes:\n  {volume}:\n    labels: {{ original: 'true' }}\n")).unwrap();
    job.volumes.push(volume.clone());
    start(&dir, &runner, &job);
    let ids = runner.resources("acceptance").unwrap();
    assert_eq!(ids.len(), 1);
    let value: serde_json::Value =
        serde_json::from_str(&docker(&["inspect", ids.first().unwrap()])).unwrap();
    assert_eq!(value[0]["HostConfig"]["RestartPolicy"]["Name"], "no");
    assert_eq!(finish(&runner).outcome, Some(Outcome::Failed(7)));
    assert_clean(&runner);
    docker(&["volume", "rm", &format!("wrq-vol-test-{volume}")]);
}

#[test]
fn docker_output_failure_preserves_stop_reason_and_rejects_bad_input() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("sleep 300");
    job.outputs.push("missing".into());
    start(&dir, &runner, &job);
    let ended = cancel_patiently(&runner, "acceptance");
    assert_eq!(ended.outcome, Some(Outcome::Cancelled));
    assert_eq!(ended.diagnostics.len(), 1);
    assert_clean(&runner);
    runner.attempt("../escape").unwrap_err();
    runner.attempt("missing").unwrap_err();
    fs::create_dir(runner.directory("broken")).unwrap();
    let attempts = runner.directory("broken").parent().unwrap().to_path_buf();
    let _ = wrq_runner::SqliteAttemptDb::open(&attempts).unwrap();
    let conn = rusqlite::Connection::open(attempts.join("attempts.sqlite")).unwrap();
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms) VALUES ('broken', 'invalid', 0, 0, 0, 1)",
        [],
    )
    .unwrap();
    assert!(runner
        .attempt("broken")
        .unwrap_err()
        .to_string()
        .contains("invalid attempt phase"));
    runner.resources("").unwrap_err();
    for (id, output, compose) in [
        ("bad.id", "good", "compose.yml"),
        ("valid", "../escape", "compose.yml"),
        ("valid", "good", "../escape"),
    ] {
        job.outputs = vec![output.into()];
        job.compose = compose.into();
        runner
            .start(RunRequest {
                id,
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
    }
    job.compose = "compose.yml".into();
    job.outputs = vec!["report".into(), "./report/data".into()];
    runner
        .start(RunRequest {
            id: "valid",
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
    let config = RunnerConfig {
        log_cap: 1,
        ..RunnerConfig::default()
    };
    assert!(matches!(
        Runner::new(dir.path().join("bad-cap"), config),
        Err(wrq_runner::Error::Invalid(_))
    ));
}

// r[verify jobs.outputs]
#[test]
fn docker_directory_outputs_replace_interrupted_copy() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("mkdir -p reports; echo new > reports/result");
    job.outputs = vec!["reports".into()];
    start(&dir, &runner, &job);
    fs::create_dir_all(runner.directory("acceptance").join("outputs/reports")).unwrap();
    fs::write(
        runner.directory("acceptance").join("outputs/reports/old"),
        "old",
    )
    .unwrap();
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    let outputs = runner.directory("acceptance").join("outputs/reports");
    assert_eq!(fs::read_to_string(outputs.join("result")).unwrap(), "new\n");
    assert!(!outputs.join("old").exists());
    assert!(!outputs.join("reports").exists());
    assert_clean(&runner);
}
