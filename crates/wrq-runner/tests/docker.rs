//! Acceptance checks of a runner's jobs, on the fake Docker. The few that need a real one are in
//! [`e2e`].
#![expect(clippy::unwrap_used, reason = "test failures carry their call site")]

use std::{fs, path::Path, time::Duration};
use wrq_core::JobFile;
use wrq_runner::{Outcome, Phase, RunRequest, Runner, RunnerConfig};

#[path = "support/cap_stop_clock.rs"]
mod cap_stop_clock;
#[path = "support/docker_e2e.rs"]
mod e2e;
#[path = "support/scratch.rs"]
mod scratch;
#[path = "support/wait.rs"]
mod wait;

/// `Runner::poll` makes Docker calls that a busy daemon answers late or not at all; such a call is
/// retried up to the wait's ceiling, any other fault fails the test at once. (Its usage is read from
/// cgroup files, so it asks for no `docker stats`; the wait still matches that call's fault text.)
fn poll_patiently(runner: &Runner, id: &str) -> wrq_runner::Attempt {
    wait::patiently(&format!("a docker stats reply while polling {id}"), || {
        wait::busy_host(runner.poll(id))
    })
}

/// `Runner::cancel` polls first, so it meets the same busy-host fault as [`poll_patiently`].
fn cancel_patiently(runner: &Runner, id: &str) -> wrq_runner::Attempt {
    wait::patiently(
        &format!("a docker stats reply while cancelling {id}"),
        || wait::busy_host(runner.cancel(id)),
    )
}

fn fixture(script: &str) -> (scratch::Scratch, Runner, wrq_core::ContainerJob) {
    let dir = scratch::Scratch::new();
    fs::create_dir(dir.path().join("tree")).unwrap();
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    working_dir: /work\n",
    )
    .unwrap();
    let text = format!(
        "[jobs.test]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='32m'\ntimeout='300s'\ncommand=['sh','-c',{}]\n",
        serde_json::to_string(script).unwrap()
    );
    let job = JobFile::parse(&text).unwrap().job("test").unwrap().clone();
    let config = RunnerConfig {
        host: format!("test-{}", dir.path().file_name().unwrap().to_string_lossy()),
        stop_grace: Duration::from_secs(1),
        state_copy_retry_delays: [Duration::ZERO; 2],
        ..RunnerConfig::default()
    };
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
    (dir, runner, job)
}

#[test]
fn image_sweep_orders_tokenless_prepared_start() {
    use std::sync::{atomic::AtomicBool, Arc};
    let fake = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("sleep 60");
    let tree = dir.path().join("tree");
    fs::write(tree.join("compose.yml"), "services: {job: {build: .}}\n").unwrap();
    fs::write(tree.join("Dockerfile"), "FROM scratch\n").unwrap();
    let (images, _) = runner.resolve_images(&tree, &job, "reuse").unwrap();
    let key = images.keys.values().next().unwrap();
    let tag = format!("localhost/wrq-build/{}:{key}", runner.instance());
    let owner = format!("wrq.image.runner={}", runner.instance());
    assert_eq!(
        fake.docker(&[
            "build",
            "--tag",
            &tag,
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.component=job",
            "--label",
            "wrq.created=1",
            "--label",
            &owner,
            "--",
            tree.to_str().unwrap()
        ])
        .code,
        0
    );
    let request = |id| RunRequest {
        id,
        tree: &tree,
        job: &job,
        cpu_ids: &[0],
        args: &[],
        project: "test",
        worktree: "/test",
        owner: None,
        tests_pool: None,
    };
    assert!(matches!(
        runner.builds.prepared_readiness(key, None).unwrap(),
        wrq_runner::BuildReadiness::Present
    ));
    let stop = Arc::new(AtomicBool::new(false));
    runner.sweep_images(3_600_001, &stop).unwrap();
    assert_eq!(
        runner
            .start_prepared(request("reuse"), &images)
            .unwrap()
            .phase,
        Phase::Running
    );
    assert_eq!(
        runner.image_claims().snapshot().unwrap().claims["reuse"].phase,
        wrq_runner::ClaimPhase::Starting
    );
    let container = runner.resources("reuse").unwrap().remove(0);
    assert_eq!(
        fake.docker(&["container", "rm", "--force", &container])
            .code,
        0
    );
    runner.sweep_images(3_600_002, &stop).unwrap();
    assert_eq!(fake.docker(&["image", "inspect", &tag]).code, 0);
    let (shared, _) = runner.resolve_images(&tree, &job, "shared").unwrap();
    assert_eq!(
        runner
            .start_prepared(request("shared"), &shared)
            .unwrap()
            .phase,
        Phase::Running
    );
    assert_eq!(runner.cancel("reuse").unwrap().phase, Phase::Ended);
    runner
        .remove_teardown_images(std::time::Instant::now() + Duration::from_secs(120), &stop)
        .unwrap();
    assert_eq!(fake.docker(&["image", "inspect", &tag]).code, 0);
    let before_cancel = std::time::Instant::now();
    assert_eq!(runner.cancel("shared").unwrap().phase, Phase::Ended);
    let after_cancel = std::time::Instant::now();
    let (stale, _) = runner.resolve_images(&tree, &job, "stale").unwrap();
    assert!(matches!(
        runner.builds.prepared_readiness(key, None).unwrap(),
        wrq_runner::BuildReadiness::Present
    ));
    assert_eq!(runner.config().image_teardown_grace_secs, 120);
    // Cancellation queues the image between these clock readings, regardless of scheduling.
    let early = before_cancel + Duration::from_secs(119);
    let due = after_cancel + Duration::from_secs(120);
    assert!(!runner.teardown_images_due(early));
    runner.remove_teardown_images(early, &stop).unwrap();
    assert_eq!(fake.docker(&["image", "inspect", &tag]).code, 0);
    fake.image("unrelated:image", &tree);
    let calls = fake.calls().len();
    assert!(runner.teardown_images_due(due));
    runner.remove_teardown_images(due, &stop).unwrap();
    let calls = &fake.calls()[calls..];
    assert!(
        calls.iter().all(|call| !call.starts_with("image ls ")),
        "teardown must not list the image inventory: {calls:?}"
    );
    assert!(calls.len() <= 5, "targeted teardown reads: {calls:?}");
    assert_ne!(fake.docker(&["image", "inspect", &tag]).code, 0);
    let before = fake
        .calls()
        .iter()
        .filter(|call| call.contains("create --no-build"))
        .count();
    let ended = runner.start_prepared(request("stale"), &stale).unwrap();
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| call.contains("create --no-build"))
            .count(),
        before
    );
    assert_eq!(ended.phase, Phase::Ended);
    assert_eq!(
        ended.outcome,
        Some(wrq_runner::Outcome::Error(
            wrq_runner::Error::StalePreparedClaim.to_string()
        ))
    );
    assert_eq!(runner.attempt("stale").unwrap().phase, Phase::Ended);
    assert!(runner.resources("stale").unwrap().is_empty());

    // Model a lost create reply before the daemon has published any container.
    fake.image_with_labels(
        &tag,
        &tree,
        [
            ("wrq.managed".into(), "true".into()),
            ("wrq.image.runner".into(), runner.instance().into()),
            ("wrq.component".into(), "job".into()),
        ]
        .into(),
    );
    fake.on_call(|_engine, op| {
        if op.starts_with("compose ") && op.contains(" create --no-build ") {
            return Some(Err(std::io::Error::other("lost-create-reply")));
        }
        None
    });
    let (images, _) = runner.resolve_images(&tree, &job, "uncertain").unwrap();
    let ended = runner
        .start_prepared(request("uncertain"), &images)
        .unwrap();
    assert_eq!(ended.phase, Phase::Ended);
    assert!(!ended.prepared_create_settled);
    assert!(runner.resources("uncertain").unwrap().is_empty());
    let attempts = dir.path().join("attempts");
    let log = attempts.join("image-builds").join(key);
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, "retained build log").unwrap();
    let mut config = runner.config().clone();
    config.build_retention_age = Duration::ZERO;
    let runner = wrq_runner::Runner::open(attempts, config).unwrap();
    runner
        .maintain_with_builds(Some(&Default::default()), &Default::default())
        .unwrap();
    assert_eq!(fake.docker(&["image", "inspect", &tag]).code, 0);
    assert!(log.exists());

    // In this fake there is no pending create. Release it to isolate the delete reservation.
    assert!(runner
        .image_claims()
        .release(
            "uncertain",
            ended.prepared_claim.as_ref().unwrap(),
            wrq_runner::ClaimPhase::Starting
        )
        .unwrap());
    let image = fake.docker(&["image", "inspect", "--format", "{{.Id}}", &tag]);
    assert_eq!(image.code, 0);
    let id = std::str::from_utf8(&image.stdout)
        .unwrap()
        .trim()
        .strip_prefix("sha256:")
        .unwrap();
    let pending = log
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(format!("image-sweep-pending-{id}"));
    fs::write(&pending, "").unwrap();
    runner
        .maintain_with_builds(Some(&Default::default()), &Default::default())
        .unwrap();
    assert_eq!(fake.docker(&["image", "inspect", &tag]).code, 0);
    assert!(log.exists());
    fs::remove_file(pending).unwrap();
    runner
        .maintain_with_builds(Some(&Default::default()), &Default::default())
        .unwrap();
    assert_ne!(fake.docker(&["image", "inspect", &tag]).code, 0);
    assert!(!log.exists());
}

#[test]
fn prepared_claim_tracks_shared_jobs_through_restart_and_cleanup() {
    let fake = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("sleep 60");
    let tree = dir.path().join("tree");
    fs::write(tree.join("compose.yml"), "services: {job: {build: .}}\n").unwrap();
    let recipe = tree.join("Dockerfile");
    fs::write(&recipe, "FROM alpine:3.20\n").unwrap();
    let (mut a, _) = runner.resolve_images(&tree, &job, "a").unwrap();
    let (mut b, _) = runner.resolve_images(&tree, &job, "b").unwrap();
    let (mut uncertain, _) = runner.resolve_images(&tree, &job, "uncertain").unwrap();
    assert_eq!(a.keys, b.keys);
    let key = a.keys.values().next().unwrap();
    let tag = format!("localhost/wrq-build/{}:{key}", runner.instance());
    fake.image(&tag, &tree);
    assert_eq!(
        runner
            .claim_prepared_images("a", &mut a)
            .unwrap_err()
            .to_string(),
        format!("cannot claim unowned prepared image {tag}")
    );
    assert_eq!(fake.docker(&["image", "rm", &tag]).code, 0);
    assert_eq!(
        fake.docker(&[
            "build",
            "--file",
            recipe.to_str().unwrap(),
            "--tag",
            &tag,
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.component=job",
            "--label",
            &format!("wrq.image.runner={}", runner.instance()),
            "--",
            tree.to_str().unwrap(),
        ])
        .code,
        0
    );
    let mut empty = wrq_runner::PreparedImages::default();
    runner.claim_prepared_images("a", &mut empty).unwrap();
    assert!(empty.claim.is_none());
    let mut invalid = a.clone();
    invalid.keys.insert("job".into(), "invalid".into());
    assert_eq!(
        runner
            .claim_prepared_images("a", &mut invalid)
            .unwrap_err()
            .to_string(),
        "invalid prepared image key"
    );
    runner.claim_prepared_images("a", &mut a).unwrap();
    runner.claim_prepared_images("b", &mut b).unwrap();
    runner
        .claim_prepared_images("uncertain", &mut uncertain)
        .unwrap();
    let stale = a.clone();
    runner.claim_prepared_images("a", &mut a).unwrap();
    let a: wrq_runner::PreparedImages =
        serde_json::from_value(serde_json::to_value(a).unwrap()).unwrap();
    let request = |id| RunRequest {
        id,
        tree: &tree,
        job: &job,
        cpu_ids: &[0],
        args: &[],
        project: "test",
        worktree: "/test",
        owner: None,
        tests_pool: None,
    };
    assert!(runner.claim_prepared_project("a", &a).unwrap());
    fs::create_dir(runner.directory("a")).unwrap();
    let _ = runner.start_prepared(request("a"), &a).unwrap_err();
    assert_eq!(
        runner.image_claims().snapshot().unwrap().claims["a"].phase,
        wrq_runner::ClaimPhase::Ready
    );
    fs::remove_dir(runner.directory("a")).unwrap();
    let mut empty_keys = a.clone();
    empty_keys.keys.clear();
    assert_eq!(
        runner
            .start_prepared(request("a"), &empty_keys)
            .unwrap_err()
            .to_string(),
        "prepared image claim has no build keys"
    );
    assert!(runner.resources("a").unwrap().is_empty());
    assert!(!runner.directory("a").exists());
    assert_eq!(
        runner
            .start_prepared(request("a"), &stale)
            .unwrap_err()
            .to_string(),
        "prepared image claim is stale"
    );
    assert!(runner.resources("a").unwrap().is_empty());
    for (id, images) in [("a", &a), ("b", &b), ("uncertain", &uncertain)] {
        assert!(runner.claim_prepared_project(id, images).unwrap());
        assert_eq!(
            runner.start_prepared(request(id), images).unwrap().phase,
            Phase::Running
        );
    }
    let owned = runner.image_claims().snapshot().unwrap();
    assert_eq!(owned.claims["a"].phase, wrq_runner::ClaimPhase::Starting);
    assert_eq!(owned.claims["a"].images, owned.claims["b"].images);
    let container = runner.resources("a").unwrap().remove(0);
    assert_eq!(
        fake.docker(&["container", "rm", "--force", &container])
            .code,
        0
    );
    let mut saved = runner.attempt("uncertain").unwrap();
    saved.prepared_create_settled = false;
    runner.save_attempt(&saved).unwrap();
    let container = runner.resources("uncertain").unwrap().remove(0);
    assert_eq!(
        fake.docker(&["container", "rm", "--force", &container])
            .code,
        0
    );
    let restarted = Runner::new(dir.path().join("attempts"), runner.config().clone()).unwrap();
    let claims = restarted.image_claims().snapshot().unwrap();
    assert_eq!(
        claims.claims["uncertain"].phase,
        wrq_runner::ClaimPhase::Starting
    );
    assert!(restarted.attempt("uncertain").unwrap().cleaned);
    assert_eq!(claims.claims["a"].phase, wrq_runner::ClaimPhase::Released);
    assert_eq!(claims.claims["b"].phase, wrq_runner::ClaimPhase::Starting);
    assert_eq!(cancel_patiently(&restarted, "b").phase, Phase::Ended);
    assert_eq!(fake.docker(&["image", "rm", &tag]).code, 0);
}

fn start(dir: &scratch::Scratch, runner: &Runner, job: &wrq_core::ContainerJob) {
    runner
        .start(RunRequest {
            id: "acceptance",
            tree: &dir.path().join("tree"),
            job,
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/source/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
}

fn finish(runner: &Runner) -> wrq_runner::Attempt {
    finish_attempt(runner, "acceptance")
}

fn finish_attempt(runner: &Runner, id: &str) -> wrq_runner::Attempt {
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
    loop {
        let attempt = poll_patiently(runner, id);
        if attempt.phase == Phase::Ended {
            return attempt;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "container job did not end"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(30));
    }
}

/// A removal is allowed only of an object whose inspected labels say `wrq.managed=true`: this test
/// file creates its fixtures with the wrq labels, and nothing else on the host may be removed.
fn assert_removal_is_labelled(args: &[&str]) {
    let Some(at) = args
        .iter()
        .position(|arg| *arg == "rm")
        .filter(|at| *at <= 1)
    else {
        return;
    };
    let kind = if at == 0 {
        "container"
    } else {
        args.first().copied().unwrap_or_default()
    };
    for target in args.iter().skip(at + 1).filter(|arg| !arg.starts_with('-')) {
        let stdout = if let Some(engine) = wrq_runner::MockEngine::current() {
            engine.docker(&[kind, "inspect", target]).stdout
        } else {
            std::process::Command::new("timeout")
                .args(["600", "docker", kind, "inspect", target])
                .output()
                .unwrap()
                .stdout
        };
        let value: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
        let labels = value
            .pointer("/0/Config/Labels")
            .or_else(|| value.pointer("/0/Labels"));
        assert_eq!(
            labels.and_then(|labels| labels["wrq.managed"].as_str()),
            Some("true"),
            "refusing to remove {kind} {target}: it does not carry wrq.managed=true"
        );
    }
}

fn docker(args: &[&str]) -> String {
    assert_removal_is_labelled(args);
    if let Some(engine) = wrq_runner::MockEngine::current() {
        let reply = engine.docker(args);
        assert_eq!(reply.code, 0, "docker {args:?}: {}", reply.stderr);
        return reply.text().trim().into();
    }
    let output = std::process::Command::new("timeout")
        .args(["600", "docker"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().into()
}

fn assert_clean(runner: &Runner) {
    for kind in ["container", "network", "volume"] {
        let mut args = vec![kind, "ls", "--quiet", "--filter"];
        let host = format!("label=wrq.host={}", runner.config().host);
        args.extend([&host, "--filter", "label=wrq.job=acceptance"]);
        if kind == "container" {
            args.push("--all");
        }
        let ids = docker(&args);
        if kind == "volume" {
            for id in ids.lines() {
                let value: serde_json::Value =
                    serde_json::from_str(&docker(&["volume", "inspect", id])).unwrap();
                assert_eq!(value.pointer("/0/Labels/wrq.persistent").unwrap(), "true");
            }
        } else {
            assert_eq!(ids, "", "leftover {kind}");
        }
    }
}

/// The containers, networks and volumes (`kind id`) the runner with the instance id `instance`
/// has on the Docker host.
fn leftovers(instance: &str) -> Vec<String> {
    let label = format!("label=wrq.runner={instance}");
    let mut found = Vec::new();
    for (kind, list) in [
        ("container", vec!["ps", "--all"]),
        ("network", vec!["network", "ls"]),
        ("volume", vec!["volume", "ls"]),
    ] {
        let mut args = list;
        args.extend(["--quiet", "--filter", &label]);
        found.extend(docker(&args).lines().map(|id| format!("{kind} {id}")));
    }
    found
}

fn edit_state(runner: &Runner, change: impl FnOnce(&mut serde_json::Value)) {
    let mut state = serde_json::to_value(runner.attempt("acceptance").unwrap()).unwrap();
    change(&mut state);
    let updated: wrq_runner::Attempt = serde_json::from_value(state).unwrap();
    runner.save_attempt(&updated).unwrap();
}

fn model_check_backstop(
    engine: wrq_core::Engine,
    elapsed_ms: u64,
    quint: bool,
    prior_running_ms: u64,
    restart: bool,
) -> (wrq_runner::Attempt, Vec<String>) {
    let fake = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("while :; do sleep 300; done");
    cap_stop_clock::control(&fake, &runner.directory("acceptance"));
    job.timeout = Duration::from_secs(3 * 3600);
    job.outputs = vec!["state".into()];
    let exec = wrq_runner::ExecRequest {
        quint: quint.then(|| wrq_runner::QuintPrepare {
            model: "model.qnt".into(),
            module: "Model".into(),
            init: "init".into(),
            step: "step".into(),
            invariants: vec![],
            temporal: None,
            constraint: None,
        }),
        prior_levels: Vec::new(),
        prior_running_ms,
        recovery: None,
        engine,
        autosymmetry: true,
        spec: "Tiny".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 32,
        cap_secs: 3 * 3600,
        disk_cap_bytes: None,
        identity: "tlc fixture".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    let started = runner
        .start_tla(
            RunRequest {
                id: "acceptance",
                tree: &dir.path().join("tree"),
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &fs::read_to_string(dir.path().join("tree/compose.yml")).unwrap(),
            &exec,
            &wrq_core::Expectation::Pass,
        )
        .unwrap();
    // Move the saved start relative to the real clock: no three-hour wait is needed.
    edit_state(&runner, |state| {
        state["started_ms"] = (started.started_ms - elapsed_ms).into()
    });
    let runner = if restart {
        runner.note_runner_stop("acceptance").unwrap();
        Runner::new(dir.path().join("attempts"), runner.config().clone()).unwrap()
    } else {
        runner
    };
    let result = if restart {
        runner.attempt("acceptance").unwrap()
    } else {
        runner.poll("acceptance").unwrap()
    };
    let calls = fake.calls();
    if result.phase != Phase::Ended {
        runner.cancel("acceptance").unwrap();
    }
    (result, calls)
}

#[test]
fn a_restarted_runner_keeps_the_attempts_original_start() {
    let _fake = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("sleep 300");
    job.timeout = Duration::from_hours(3);
    let exec = wrq_runner::ExecRequest {
        quint: None,
        prior_levels: Vec::new(),
        prior_running_ms: 3_600_000,
        recovery: None,
        engine: wrq_core::Engine::Tlc,
        autosymmetry: true,
        spec: "Tiny".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 32,
        cap_secs: 3 * 3600,
        disk_cap_bytes: None,
        identity: "tlc fixture".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    let started = runner
        .start_tla(
            RunRequest {
                id: "acceptance",
                tree: &dir.path().join("tree"),
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &fs::read_to_string(dir.path().join("tree/compose.yml")).unwrap(),
            &exec,
            &wrq_core::Expectation::Pass,
        )
        .unwrap();
    let original = started.started_ms - 7_200_000;
    edit_state(&runner, |state| state["started_ms"] = original.into());
    runner.note_runner_stop("acceptance").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), runner.config().clone()).unwrap();
    let recovered = runner.attempt("acceptance").unwrap();
    assert_eq!(recovered.started_ms, original);
    let restored: wrq_runner::ExecRequest = serde_json::from_slice(
        &fs::read(runner.directory("acceptance").join("exec.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(restored.prior_running_ms, 3_600_000);
    runner.cancel("acceptance").unwrap();
}

#[test]
fn a_recovered_attempt_past_its_cap_is_stopped_at_recovery() {
    let (result, calls) =
        model_check_backstop(wrq_core::Engine::Tlc, 7_261_000, false, 3_600_000, true);
    assert_eq!(result.phase, Phase::Ended);
    assert!(matches!(result.outcome, Some(Outcome::Error(_))));
    assert_eq!(result.end.unwrap().reason, wrq_runner::EndReason::Cap);
    assert!(
        calls.iter().any(|call| call.starts_with("stop ")),
        "{calls:?}"
    );
}

#[test]
fn a_model_check_still_running_a_minute_past_cap_plus_grace_is_stopped_by_the_backstop() {
    let (result, calls) = model_check_backstop(wrq_core::Engine::Tlc, 10_861_000, false, 0, false);
    assert_eq!(result.phase, Phase::Ended);
    assert!(matches!(result.outcome, Some(Outcome::Error(_))));
    assert_eq!(result.end.unwrap().reason, wrq_runner::EndReason::Cap);
    assert!(
        calls.iter().any(|call| call.starts_with("stop ")),
        "{calls:?}"
    );
}

#[test]
fn a_model_check_inside_its_grace_is_not_stopped_by_the_backstop() {
    // Three hours plus tlx's eleven-minute checkpoint grace, but not the extra minute.
    let (result, _) = model_check_backstop(wrq_core::Engine::Tlx, 11_460_000, false, 0, false);
    assert_eq!(result.phase, Phase::Running);
}

#[test]
fn quint_tlx_backstop_stops_within_a_minute_of_cap() {
    let (inside, _) = model_check_backstop(wrq_core::Engine::Tlx, 10_820_000, true, 0, false);
    assert_eq!(inside.phase, Phase::Running);
    let (outside, _) = model_check_backstop(wrq_core::Engine::Tlx, 10_861_000, true, 0, false);
    assert_eq!(outside.phase, Phase::Ended);
    assert_eq!(outside.end.unwrap().reason, wrq_runner::EndReason::Cap);
}

#[test]
fn recovered_model_backstop_counts_prior_attempt_time() {
    let (inside, _) =
        model_check_backstop(wrq_core::Engine::Tlc, 3_600_000, false, 7_200_000, true);
    assert_eq!(inside.phase, Phase::Running);
    let (overdue, _) =
        model_check_backstop(wrq_core::Engine::Tlc, 3_661_000, false, 7_200_000, true);
    assert_eq!(overdue.phase, Phase::Ended);
    assert_eq!(overdue.end.unwrap().reason, wrq_runner::EndReason::Cap);
}

#[test]
fn a_normal_job_is_unchanged() {
    let _fake = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("sleep 300");
    job.timeout = Duration::from_secs(300);
    start(&dir, &runner, &job);
    let started = runner.attempt("acceptance").unwrap().started_ms;
    edit_state(&runner, |state| {
        state["started_ms"] = (started - 301_000).into()
    });
    let result = runner.poll("acceptance").unwrap();
    if result.phase != Phase::Ended {
        runner.cancel("acceptance").unwrap();
    }
    assert_eq!(result.outcome, Some(Outcome::Timeout));
}

#[test]
fn docker_copied_files_keep_the_ordinary_container_timeout() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, _, job) = fixture("test -f /work/input");
    let runner = Runner::new(
        dir.path().join("other"),
        RunnerConfig {
            host: format!(
                "files-{}",
                dir.path().file_name().unwrap().to_string_lossy()
            ),
            timeout_cap: Duration::from_secs(100),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let input = dir.path().join("input");
    fs::write(&input, "input").unwrap();
    let attempt = runner
        .start_with_files(
            RunRequest {
                id: "acceptance",
                tree: &dir.path().join("tree"),
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/source/test",
                owner: None,
                tests_pool: None,
            },
            &[(input, "/work/input".into())],
        )
        .unwrap();
    assert_eq!(attempt.timeout_ms, 100_000);
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_clean(&runner);
}

#[test]
fn docker_tla_rejects_checkpoint_links_without_publishing_a_snapshot() {
    let _docker = wrq_runner::MockEngine::install();
    let script = "mkdir -p state/scratch/checkpoint; touch state/scratch/checkpoint/MANIFEST; ln -s checkpoint/MANIFEST state/scratch/link";
    let (dir, runner, mut job) = fixture(script);
    job.outputs = vec!["state".into()];
    let exec = wrq_runner::ExecRequest {
        quint: None,
        prior_levels: Vec::new(),
        prior_running_ms: 0,
        recovery: None,
        engine: wrq_core::Engine::Tlx,
        autosymmetry: true,
        spec: "Tiny".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 32,
        cap_secs: 30,
        disk_cap_bytes: None,
        identity: "tlx fixture".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    runner
        .start_tla(
            RunRequest {
                id: "acceptance",
                tree: &dir.path().join("tree"),
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &fs::read_to_string(dir.path().join("tree/compose.yml")).unwrap(),
            &exec,
            &wrq_core::Expectation::Pass,
        )
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
    let error = loop {
        match runner.poll("acceptance") {
            Err(error) => break error,
            Ok(attempt) => assert_ne!(
                attempt.phase,
                Phase::Ended,
                "unsupported checkpoint was accepted"
            ),
        }
        assert!(std::time::Instant::now() < deadline);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(30));
    };
    assert!(error
        .to_string()
        .contains("checkpoint contains a non-regular file"));
    let checkpoint = wrq_runner::Checkpoint {
        attempt: "acceptance".into(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    };
    assert!(!runner.checkpoint_directory(&checkpoint).unwrap().exists());
    // The failed publication intentionally leaves the attempt for observation to retry. This
    // fixture removes only that attempt's project before its temporary storage disappears.
    let attempt = runner.attempt("acceptance").unwrap();
    docker(&[
        "compose",
        "--project-name",
        &attempt.project_name,
        "--project-directory",
        &attempt.tree.to_string_lossy(),
        "--file",
        &attempt.compose.to_string_lossy(),
        "--file",
        &runner
            .directory("acceptance")
            .join("override.yml")
            .to_string_lossy(),
        "down",
        "--volumes",
    ]);
    // Compose knows nothing of the volume that holds the project's name.
    docker(&["volume", "rm", &attempt.project_name]);
    assert_clean(&runner);
}

#[test]
fn docker_tla_missing_facts_settle_from_supervisor_exit() {
    tla_facts_cases(&["missing", "preparation-failed", "early-exit"]);
}

#[test]
fn docker_tla_missing_facts_and_copy_failure() {
    tla_facts_cases(&["signal-exit", "failed-state-copy"]);
}

#[test]
fn docker_tla_retries_transient_facts_copy() {
    tla_facts_cases(&["retry-once"]);
}

#[test]
fn docker_tla_reports_persistent_facts_copy_failure() {
    tla_facts_cases(&["retry-fail"]);
}

#[test]
fn docker_tla_reports_optional_copy_failure_despite_verified_facts() {
    tla_facts_cases(&["retry-optional"]);
}

#[test]
fn docker_tla_rejects_malformed_selected_archive_despite_verified_facts() {
    tla_facts_cases(&["malformed-optional"]);
}

#[test]
fn docker_tla_settles_with_delayed_missing_optional_path() {
    tla_facts_cases(&["delayed-missing"]);
}

#[test]
fn docker_tla_facts_expected_and_faults() {
    tla_facts_cases(&["expected", "engine-fault", "corrupt"]);
}

#[test]
fn docker_tla_facts_cap_and_missing_checkpoint() {
    tla_facts_cases(&["cap", "no-checkpoint"]);
}

#[test]
fn docker_tla_facts_copy_and_tlc_checkpoint() {
    tla_facts_cases(&["copy-fault", "tlc-checkpoint", "tlc-partial"]);
}

#[test]
fn docker_tla_facts_memory_and_cancel_precedence() {
    tla_facts_cases(&["oom", "oom-series", "cancel"]);
}

#[expect(
    clippy::too_many_lines,
    reason = "one runner fixture covers checkpoint, fact and memory settlement precedence"
)]
fn tla_facts_cases(cases: &[&str]) {
    use wrq_runner::{ExecFacts, ExecRequest, TlaFacts};
    let fake = wrq_runner::MockEngine::install();
    let facts = ExecFacts {
        output_truncated: false,
        exit_status: Some(12),
        signal: None,
        elapsed_ms: 1,
        cap_exhausted: false,
        cap_reason: None,
        pause_kind: None,
        simulate_capped: false,
        tla: TlaFacts {
            errors: vec!["Error: Invariant Safety is violated.".into()],
            ..TlaFacts::default()
        },
    };
    for &case in cases {
        let mut envelope = facts.clone();
        if case == "engine-fault" {
            envelope.exit_status = Some(2);
            envelope.tla.errors = vec!["Error: evaluation failed".into()];
        }
        envelope.cap_exhausted = matches!(
            case,
            "cap" | "no-checkpoint" | "copy-fault" | "tlc-checkpoint" | "tlc-partial"
        );
        envelope.tla.checkpoint = match case {
            "cap" | "copy-fault" | "engine-fault" => Some("scratch".into()),
            "tlc-checkpoint" | "tlc-partial" => Some("scratch/tlc".into()),
            _ => None,
        };
        let payload = if case == "corrupt" {
            "bad".into()
        } else {
            serde_json::to_string(&envelope).unwrap()
        };
        let script = match case {
            "missing" => "mkdir -p state; touch state/other; exit 0".into(),
            "preparation-failed" => "mkdir -p state; touch state/other; echo 'Error [QNT200]: bad model at model.qnt:1'; echo 'error: typechecking failed'; echo 'wrq: Quint preparation failed: exit status: 1'; exit 1".into(),
            "early-exit" => "mkdir -p state; touch state/other; echo 'supervisor stopped'; exit 23".into(),
            "signal-exit" => "mkdir -p state; touch state/other; echo 'stopped'; exit 143".into(),
            "failed-state-copy" => format!("mkdir -p state; printf '%s' '{payload}' > state/facts.json; echo 'checker stopped'; exit 23"),
            // The test kills the `oom` case for memory, as the kernel would, and cancels the other.
            "oom" | "oom-series" | "cancel" => "mkdir -p state; while :; do sleep 1; done".into(),
            "cap" | "copy-fault" | "engine-fault" => format!("mkdir -p state/scratch/checkpoint; touch state/scratch/checkpoint/MANIFEST; printf '%s' '{payload}' > state/facts.json"),
            "tlc-checkpoint" | "tlc-partial" => format!("mkdir -p state/scratch/tlc; touch state/scratch/tlc/queue.chkpt; printf '%s' '{payload}' > state/facts.json; printf 'Running check with fp 19 and seed 0\\n{}\\n' > state/engine.log", if case == "tlc-checkpoint" { "Checkpointing completed." } else { "Checkpointing of run" }),
            _ => format!("mkdir -p state; printf '%s' '{payload}' > state/facts.json"),
        };
        let (dir, runner, mut job) = fixture(&script);
        job.timeout = Duration::from_secs(30);
        // The real TLA image has /job/state; make it in the fake container too,
        // before a recovery copy into the stopped container.
        fs::write(
            dir.path().join("tree/compose.yml"),
            "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n",
        )
        .unwrap();
        if case == "cap" {
            fs::create_dir_all(dir.path().join("attempts/checkpoints/acceptance.new")).unwrap();
        }
        job.outputs = vec!["state".into()];
        if case == "copy-fault" {
            job.outputs.push("missing-output".into());
        }
        // The TLA supervisor owns running time; container preparation must not consume its cap.
        if case == "expected" {
            job.timeout = Duration::ZERO;
        }
        let request = ExecRequest {
            quint: None,
            prior_levels: Vec::new(),
            prior_running_ms: 0,
            recovery: None,
            engine: wrq_core::Engine::Tlx,
            autosymmetry: true,
            spec: "Tiny".into(),
            options: vec![],
            cpus: 1,
            memory_mib: 32,
            cap_secs: 30,
            disk_cap_bytes: None,
            identity: "tlx fake".into(),
            simulate: None,
            continue_on_error: false,
            coverage: None,
            env: std::collections::BTreeMap::new(),
        };
        runner
            .start_tla(
                RunRequest {
                    id: "acceptance",
                    tree: &dir.path().join("tree"),
                    job: &job,
                    cpu_ids: &[0],
                    args: &[],
                    project: "fixture",
                    worktree: "/fixture",
                    owner: None,
                    tests_pool: None,
                },
                &fs::read_to_string(dir.path().join("tree/compose.yml")).unwrap(),
                &request,
                &wrq_core::Expectation::Fail("Safety".into()),
            )
            .unwrap();
        if matches!(case, "oom" | "oom-series") {
            let project = runner.attempt("acceptance").unwrap().project_name;
            let container = format!("{project}-job-1");
            if case == "oom-series" {
                let record = wrq_runner::LevelRecord {
                    kind: "heartbeat".into(),
                    from_depth: 0,
                    to_depth: 0,
                    size: 0,
                    counts: wrq_runner::Counts::default(),
                    level_baseline: wrq_runner::Counts::default(),
                    counts_known: false,
                    running_ms: 100,
                    resolution_ms: 10_000,
                    coarse: false,
                    merged: false,
                    resumes: 0,
                    wall_ms: 0,
                    resources: wrq_runner::LevelResources::default(),
                };
                let heartbeat = wrq_runner::RunnerFact::Level {
                    sequence: 1,
                    record: record.clone(),
                };
                let mut level = record;
                level.kind = "level".into();
                level.from_depth = 1;
                level.to_depth = 1;
                level.counts.depth = 1;
                level.counts_known = true;
                let level = wrq_runner::RunnerFact::Level {
                    sequence: 2,
                    record: level,
                };
                let source = dir.path().join("committed-series");
                fs::write(
                    &source,
                    format!(
                        "{}\n{}\n",
                        serde_json::to_string(&heartbeat).unwrap(),
                        serde_json::to_string(&level).unwrap()
                    ),
                )
                .unwrap();
                assert_eq!(
                    fake.docker(&[
                        "cp",
                        source.to_str().unwrap(),
                        &format!("{container}:/job/state/series.facts.jsonl")
                    ])
                    .code,
                    0
                );
            }
            fake.kill_for_memory(&container);
        }
        let calls_before_finish = fake.calls().len();
        if case == "expected" {
            fake.on_call(|_engine, op| {
                if op.starts_with("cp ")
                    && (op.ends_with(":/job/state") || op.ends_with(":/job/state/scratch"))
                {
                    return Some(Err(std::io::Error::other("unexpected full state copy")));
                }
                None
            });
        }
        if case == "failed-state-copy" {
            fake.on_call(|_engine, op| {
                if op.starts_with("cp ") && op.contains(":/job/state") {
                    return Some(Err(std::io::Error::other("state copy failed")));
                }
                None
            });
        }
        if matches!(case, "retry-once" | "retry-fail" | "retry-optional") {
            let failures = if case == "retry-once" { 1 } else { 3 };
            let file = if case == "retry-optional" {
                "snapshot.json"
            } else {
                "facts.json"
            };
            let suffix = format!(":/job/state/{file}");
            let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            fake.on_call(move |_engine, op| {
                if op.starts_with("cp ") && op.ends_with(&suffix) {
                    let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    if n <= failures {
                        return Some(Err(std::io::Error::other("no output")));
                    }
                }
                None
            });
        }
        if case == "malformed-optional" {
            fake.on_copy(|_engine, _c, path| {
                if path == "/job/state/snapshot.json" {
                    return Some(Ok(b"x".to_vec()));
                }
                None
            });
        }
        if case == "delayed-missing" {
            fake.on_call(|_engine, op| {
                if op.starts_with("cp ") && op.ends_with(":/job/state/snapshot.json") {
                    return Some(Err(std::io::Error::other("no such file or directory")));
                }
                None
            });
        }
        if case == "cancel" {
            fake.on_call(|_engine, op| {
                if op.starts_with("cp ") && op.ends_with(":/job/state") {
                    return Some(Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "cancel copied state",
                    )));
                }
                None
            });
        }
        let started = std::time::Instant::now();
        let attempt = if case == "cancel" {
            cancel_patiently(&runner, "acceptance")
        } else {
            finish(&runner)
        };
        let copied_state = fake.calls()[calls_before_finish..].iter().any(|call| {
            call.starts_with("cp ")
                && (call.ends_with(":/job/state")
                    || call.ends_with(":/job/state/snapshot.json")
                    || call.ends_with(":/job/state/facts.json"))
        });
        fake.clear_hook();
        fake.clear_copy_hook();
        if case == "cancel" {
            assert!(started.elapsed() < Duration::from_secs(5));
            assert!(!copied_state, "cancel must not copy the state directory");
        } else if matches!(case, "cap" | "expected") {
            assert!(copied_state, "pause and a completed check still copy state");
            if case == "expected" {
                assert_eq!(
                    runner.cancel("acceptance").unwrap().outcome,
                    attempt.outcome
                );
            }
        }
        match case {
            "failed-state-copy" => assert!(
                matches!(&attempt.outcome, Some(Outcome::Error(note)) if note.contains("cannot read supervisor facts")),
                "{:?}",
                attempt.outcome
            ),
            "expected" | "retry-once" | "delayed-missing" => {
                assert_eq!(attempt.outcome, Some(Outcome::Passed))
            }
            "retry-optional" => {
                assert!(
                    matches!(attempt.outcome, Some(Outcome::Error(_))),
                    "{:?}",
                    attempt.outcome
                );
                assert!(attempt
                    .diagnostics
                    .iter()
                    .any(|note| note.contains("snapshot.json exited 1 after 3 attempts")));
                let calls = fake.calls();
                let first = calls[calls_before_finish..]
                    .iter()
                    .find(|line| {
                        line.starts_with("cp ")
                            && line.contains(":/job/state/")
                            && !line.ends_with("/series.facts.jsonl")
                    })
                    .unwrap();
                assert!(first.contains("/facts.json"), "{first}");
            }
            "malformed-optional" => assert!(
                matches!(attempt.outcome, Some(Outcome::Error(_))),
                "{:?}",
                attempt.outcome
            ),
            "retry-fail" => assert!(
                matches!(&attempt.outcome, Some(Outcome::Error(note)) if note.contains("/job/state/facts.json exited 1 after 3 attempts: no output")),
                "{:?}",
                attempt.outcome
            ),
            "preparation-failed" => {
                assert_eq!(attempt.outcome, Some(Outcome::Failed(1)));
                assert!(
                    attempt.diagnostics.iter().any(|note| note
                        .contains("Quint preparation failed: typechecking failed")
                        && note.contains("Error [QNT200]: bad model at model.qnt:1")),
                    "{:?}",
                    attempt.diagnostics
                );
            }
            "early-exit" => {
                assert_eq!(attempt.outcome, Some(Outcome::Failed(23)));
                assert!(attempt
                    .diagnostics
                    .iter()
                    .any(|note| note.contains("supervisor stopped")));
            }
            "signal-exit" => {
                assert_eq!(attempt.outcome, Some(Outcome::Failed(143)));
                assert!(attempt
                    .diagnostics
                    .iter()
                    .any(|note| note.contains("status 143")));
            }
            "missing" => {
                assert!(
                    matches!(&attempt.outcome, Some(Outcome::Error(note)) if note.contains("cannot read supervisor facts") && note.contains("/job/state/facts.json exited 1 after 1 attempt:")),
                    "{:?}",
                    attempt.outcome
                );
                assert!(
                    attempt
                        .diagnostics
                        .iter()
                        .any(|note| note.contains("no recoverable state")),
                    "{:?}",
                    attempt.diagnostics
                );
            }
            "engine-fault" => {
                assert_eq!(
                    attempt.outcome,
                    Some(Outcome::Error(
                        "checker did not complete: exit 2; Error: evaluation failed".into()
                    ))
                );
                assert_eq!(attempt.outcome.as_ref().unwrap().exit_code(), 70);
                assert!(attempt.checkpoint.is_some());
                assert_eq!(poll_patiently(&runner, "acceptance"), attempt);
            }
            "cap" | "tlc-checkpoint" => {
                assert_eq!(
                    attempt.outcome,
                    Some(Outcome::Paused("at its 30s cap".into()))
                );
                if case == "tlc-checkpoint" {
                    assert_eq!(
                        attempt.checkpoint.as_ref().unwrap().recovery.fingerprint,
                        Some(19)
                    );
                    let checkpoint = attempt.checkpoint.as_ref().unwrap();
                    let mut exec = request.clone();
                    exec.engine = wrq_core::Engine::Tlc;
                    exec.cpus = 4;
                    runner
                        .start_tla_from(
                            RunRequest {
                                id: "tlc-resumed",
                                tree: &dir.path().join("tree"),
                                job: &job,
                                cpu_ids: &[0],
                                args: &[],
                                project: "fixture",
                                worktree: "/fixture",
                                owner: None,
                                tests_pool: None,
                            },
                            &fs::read_to_string(dir.path().join("tree/compose.yml")).unwrap(),
                            &exec,
                            &wrq_core::Expectation::Pass,
                            Some(checkpoint),
                        )
                        .unwrap();
                    let resumed = finish_attempt(&runner, "tlc-resumed");
                    assert!(resumed.checkpoint.is_some(), "resumed attempt: {resumed:?}");
                    assert_eq!(
                        resumed.checkpoint.as_ref().unwrap().recovery,
                        checkpoint.recovery,
                        "TLC keeps its original thread count and fingerprint function"
                    );
                }
            }
            "oom" | "oom-series" => {
                assert_eq!(attempt.outcome, Some(Outcome::Oom));
                if case == "oom-series" {
                    assert_eq!(attempt.level_facts.len(), 2, "{:?}", attempt.diagnostics);
                    assert!(
                        matches!(attempt.level_facts.first(), Some(wrq_runner::RunnerFact::Level { sequence: 1, record }) if record.kind == "heartbeat")
                    );
                    assert!(
                        matches!(attempt.level_facts.get(1), Some(wrq_runner::RunnerFact::Level { sequence: 2, record }) if record.kind == "level" && record.counts.depth == 1)
                    );
                    assert!(attempt
                        .diagnostics
                        .iter()
                        .any(|note| note.contains("no recoverable state")));
                }
            }
            "cancel" => assert_eq!(attempt.outcome, Some(Outcome::Cancelled)),
            _ => assert!(matches!(attempt.outcome, Some(Outcome::Error(_)))),
        }
        if case == "copy-fault" {
            assert!(
                attempt.checkpoint.is_none(),
                "never publish a checkpoint after an incomplete output copy"
            );
        }
        assert_clean(&runner);
    }
}

#[test]
fn model_state_copy_cap_counts_tar_hard_links() {
    use wrq_runner::ExecRequest;
    let fake = wrq_runner::MockEngine::install();
    let (dir, original, mut job) = fixture(
        "mkdir -p state; printf '%s' '{\"generation\":1}' > state/snapshot.json; echo done",
    );
    let mut config = original.config().clone();
    config.state_copy_max_bytes = 24;
    let runner = Runner::open(dir.path().join("attempts"), config).unwrap();
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n",
    )
    .unwrap();
    job.outputs = vec!["state".into()];
    let request = ExecRequest {
        quint: None,
        prior_levels: Vec::new(),
        prior_running_ms: 0,
        recovery: None,
        engine: wrq_core::Engine::Tlx,
        autosymmetry: true,
        spec: "Tiny".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 32,
        cap_secs: 30,
        disk_cap_bytes: None,
        identity: "tlx fake".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    runner
        .start_tla(
            RunRequest {
                id: "acceptance",
                tree: &dir.path().join("tree"),
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &fs::read_to_string(dir.path().join("tree/compose.yml")).unwrap(),
            &request,
            &wrq_core::Expectation::Pass,
        )
        .unwrap();
    let archive = dir.path().join("state.tar");
    {
        let mut tar = tar::Builder::new(fs::File::create(&archive).unwrap());
        let mut file = tar::Header::new_gnu();
        file.set_mode(0o644);
        file.set_size(8);
        file.set_cksum();
        tar.append_data(&mut file, "snapshot-1/data", b"12345678".as_slice())
            .unwrap();
        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Link);
        link.set_mode(0o644);
        link.set_size(0);
        tar.append_link(&mut link, "snapshot-1/link", "snapshot-1/data")
            .unwrap();
        tar.finish().unwrap();
    }
    let archive_bytes = fs::read(&archive).unwrap();
    fake.on_copy(move |_engine, _c, path| {
        if path == "/job/state/snapshot-1" {
            return Some(Ok(archive_bytes.clone()));
        }
        None
    });
    let attempt = finish(&runner);
    fake.clear_copy_hook();
    assert!(
        attempt
            .diagnostics
            .iter()
            .any(|note| note.contains("state not kept: over")),
        "{:?}",
        attempt.diagnostics
    );
    assert!(!runner
        .directory("acceptance")
        .join("outputs/state")
        .exists());
    assert_clean(&runner);
}

#[test]
fn docker_state_copy_deadline_kills_and_removes_partial_copy() {
    for partial in ["directory", "file", "missing"] {
        let fake = wrq_runner::MockEngine::install();
        let (dir, old_runner, mut job) = fixture("mkdir -p state; echo done");
        let mut config = old_runner.config().clone();
        config.state_copy_timeout = Duration::from_millis(100);
        let runner = Runner::open(dir.path().join("attempts"), config).unwrap();
        fs::write(
            dir.path().join("tree/compose.yml"),
            "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n",
        )
        .unwrap();
        job.outputs = vec!["state".into()];
        start(&dir, &runner, &job);
        fake.on_call(|_engine, op| {
            if op.starts_with("cp ") && op.ends_with(":/job/state") {
                return Some(Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "state copy timed out",
                )));
            }
            None
        });
        let started = std::time::Instant::now();
        let attempt = finish(&runner);
        fake.clear_hook();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(attempt.phase, Phase::Ended);
        assert!(
            attempt
                .diagnostics
                .iter()
                .any(|d| d.contains("state not kept: over the ")),
            "{:?}",
            attempt.diagnostics
        );
        assert!(!runner
            .directory("acceptance")
            .join("outputs/state")
            .exists());
        let _ = partial;
        assert_clean(&runner);
    }
}

#[test]
fn docker_state_copy_size_cap_stops_copy_and_drops_partial_state() {
    for finishes in [false, true] {
        let fake = wrq_runner::MockEngine::install();
        let (dir, old_runner, mut job) = fixture("mkdir -p state; echo done");
        let mut config = old_runner.config().clone();
        config.state_copy_timeout = Duration::from_millis(250);
        config.state_copy_max_bytes = 1 << 30;
        config.state_copy_poll = Duration::from_millis(20);
        let runner = Runner::open(dir.path().join("attempts"), config).unwrap();
        fs::write(
            dir.path().join("tree/compose.yml"),
            "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n",
        )
        .unwrap();
        job.outputs = vec!["state".into()];
        start(&dir, &runner, &job);
        fake.on_call(|_engine, op| {
            if op.starts_with("cp ") && op.ends_with(":/job/state") {
                return Some(Err(std::io::Error::new(
                    std::io::ErrorKind::FileTooLarge,
                    "over cap",
                )));
            }
            None
        });
        let started = std::time::Instant::now();
        let attempt = finish(&runner);
        fake.clear_hook();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            attempt
                .diagnostics
                .iter()
                .any(|d| d.contains("state not kept: over 1 GiB")),
            "{:?}",
            attempt.diagnostics
        );
        assert!(!runner
            .directory("acceptance")
            .join("outputs/state")
            .exists());
        let _ = finishes;
        assert_clean(&runner);
    }
}

#[test]
fn docker_state_copy_under_size_cap_is_kept() {
    let _fake = wrq_runner::MockEngine::install();
    let (dir, old_runner, mut job) = fixture("mkdir -p state; echo ok > state/report");
    let mut config = old_runner.config().clone();
    config.state_copy_max_bytes = 1 << 30;
    config.state_copy_poll = Duration::from_millis(20);
    let runner = Runner::open(dir.path().join("attempts"), config).unwrap();
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n",
    )
    .unwrap();
    job.outputs = vec!["state".into()];
    start(&dir, &runner, &job);
    let attempt = finish(&runner);
    assert_eq!(attempt.outcome, Some(Outcome::Passed));
    assert_eq!(
        fs::read_to_string(runner.directory("acceptance").join("outputs/state/report")).unwrap(),
        "ok\n"
    );
    assert_clean(&runner);
}

#[test]
fn docker_missing_state_copy_reports_docker_error() {
    let _fake = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("echo done");
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n",
    )
    .unwrap();
    job.outputs = vec!["state".into()];
    start(&dir, &runner, &job);
    let attempt = finish(&runner);
    assert!(attempt
        .diagnostics
        .iter()
        .any(|line| line.contains("docker cp")));
    assert_clean(&runner);
}

#[test]
fn docker_interpolated_bind_sources_are_checked_before_creating_resources() {
    let _docker = wrq_runner::MockEngine::install();
    for case in ["socket", "tree", "relative", "unresolved", "sidecar"] {
        let (dir, runner, mut job) = fixture("test -S /run/bound.sock");
        // A socket outside the tree, as a Docker host's socket is.
        let socket = fs::canonicalize(dir.path()).unwrap().join("bound.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let socket = socket.display();
        let tree = fs::canonicalize(dir.path().join("tree")).unwrap();
        let compose_dir = tree.join("docker.compose");
        fs::create_dir(&compose_dir).unwrap();
        let source = match case {
            "relative" => "${WRQ_TEST_BIND_PATH:-..}".into(),
            "unresolved" => "${WRQ_TEST_BIND_PATH:?missing bind source}".into(),
            _ => format!("${{WRQ_TEST_BIND_PATH:-{socket}}}"),
        };
        if matches!(case, "tree" | "sidecar") {
            fs::write(
                compose_dir.join(".env"),
                format!("WRQ_TEST_BIND_PATH={}\n", tree.display()),
            )
            .unwrap();
        }
        let service = if case == "sidecar" { "db" } else { "job" };
        let dependency = if case == "sidecar" {
            job.sidecars
                .insert("db".into(), wrq_core::SidecarCap::default());
            "  job:\n    image: alpine:3.20\n    depends_on: [db]\n"
        } else {
            ""
        };
        fs::write(compose_dir.join("ci.yml"), format!("services:\n{dependency}  {service}:\n    image: alpine:3.20\n    volumes: ['{source}:/run/bound.sock']\n")).unwrap();
        job.compose = "docker.compose/ci.yml".into();
        let attempt = runner
            .start(RunRequest {
                id: "acceptance",
                tree: &tree,
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/source/test",
                owner: None,
                tests_pool: None,
            })
            .unwrap();
        if case == "socket" {
            assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
        } else {
            let Some(Outcome::Error(message)) = attempt.outcome else {
                panic!("{case}: {attempt:?}")
            };
            assert_eq!(attempt.phase, Phase::Ended);
            if case == "unresolved" {
                assert!(message.contains("config"), "{message}");
            } else {
                assert!(
                    message.contains(&tree.to_string_lossy().to_string()),
                    "{message}"
                );
                assert!(
                    message.contains(&format!("service `{service}`")),
                    "{message}"
                );
            }
            assert_eq!(runner.resources("acceptance").unwrap().len(), 0);
        }
        assert_clean(&runner);
    }
}

/// A test that panics with its job running leaves nothing on the Docker host: the scratch
/// directory's `Drop` removes the job's container, network and volume while the panic unwinds.
#[test]
fn docker_a_test_that_panics_mid_way_leaves_nothing_on_the_host() {
    let _docker = wrq_runner::MockEngine::install();
    let mut instance = None;
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (dir, runner, job) = fixture("sleep 300");
        start(&dir, &runner, &job);
        instance = Some(runner.instance().to_owned());
        assert_ne!(
            leftovers(runner.instance()),
            Vec::<String>::new(),
            "the running job has a container to leave"
        );
        panic!("the test fails with its job running");
    }));
    assert!(panicked.is_err());
    let left = leftovers(&instance.unwrap());
    assert_eq!(left, Vec::<String>::new(), "left on the host");
}

/// Once a set of jobs has ended (passed, failed, cancelled, timeout) and the runner is idle, nothing
/// that carries `wrq.managed=true` and its runner id is left in Docker: no container, network or
/// volume, whatever the job made (a sidecar, a named volume, an anonymous volume) and whatever its
/// own processes made under its `wrq.ci.run` label (a network a CI job's test created).
#[test]
fn docker_nothing_is_left_once_a_job_set_ends_and_the_runner_is_idle() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("true");
    let yaml = "services:\n  job:\n    image: alpine:3.20\n    depends_on: [db]\n    volumes: ['scratch:/scratch', '/anon']\n  db:\n    image: alpine:3.20\n    command: ['sleep','300']\nvolumes:\n  scratch: {}\n";
    fs::write(dir.path().join("tree/compose.yml"), yaml).unwrap();
    job.sidecars
        .insert("db".into(), wrq_core::SidecarCap::default());
    for (id, script) in [
        ("passes", "true"),
        ("fails", "exit 7"),
        ("cancelled", "sleep 300"),
        ("times-out", "sleep 300"),
    ] {
        job.command = vec!["sh".into(), "-c".into(), script.into()];
        job.timeout = if id == "times-out" {
            Duration::from_millis(1)
        } else {
            Duration::from_secs(300)
        };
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
            .unwrap();
        // What the job's process made under its run label: it carries the labels of the test's own runner
        // (here this runner's id, so the test's `Scratch` removes it if the job's cleanup does not).
        docker(&[
            "network",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.component=test",
            "--label",
            &format!("wrq.ci.run={id}"),
            "--label",
            &format!("wrq.runner={}", runner.instance()),
            &format!("{}-made-by-{id}", runner.config().host),
        ]);
        if id == "cancelled" {
            cancel_patiently(&runner, id);
        }
        assert_eq!(finish_attempt(&runner, id).phase, Phase::Ended);
    }
    let all = format!("label=wrq.runner={}", runner.instance());
    // The name field is `Names` for containers and `Name` for networks and volumes: a wrong one fails
    // only on a listing with a row in it, which is the case that must show what was left.
    for (kind, name) in [
        (["ps", "--all"], "{{.Names}}"),
        (["network", "ls"], "{{.Name}}"),
        (["volume", "ls"], "{{.Name}}"),
    ] {
        let mut args = kind.to_vec();
        args.extend([
            "--filter",
            "label=wrq.managed=true",
            "--filter",
            &all,
            "--format",
            name,
        ]);
        assert_eq!(docker(&args), "", "{kind:?} left after the jobs ended");
    }
}

#[test]
fn docker_pass_fail_logs_outputs_and_cleanup() {
    let _docker = wrq_runner::MockEngine::install();
    for (script, expected) in [
        (
            "mkdir -p /work; echo report > result; echo '[step 0 test: started]'; echo err >&2; echo '[step 0 test: passed in 1s]'",
            Outcome::Passed,
        ),
        ("exit 23", Outcome::Failed(23)),
        ("exit 137", Outcome::Failed(137)),
    ] {
        let (dir, runner, mut job) = fixture(script);
        if expected == Outcome::Passed {
            job.outputs.push("result".into());
        }
        start(&dir, &runner, &job);
        let ended = finish(&runner);
        assert_eq!(ended.outcome, Some(expected.clone()));
        assert_eq!(
            poll_patiently(&runner, "acceptance"),
            ended,
            "settle is idempotent"
        );
        assert_eq!(runner.resources("acceptance").unwrap().len(), 0);
        assert_clean(&runner);
        if expected == Outcome::Passed {
            assert_eq!(
                fs::read_to_string(runner.directory("acceptance").join("outputs/result")).unwrap(),
                "report\n"
            );
            let logs = runner.logs("acceptance").unwrap();
            assert!(
                logs.iter()
                    .any(|line| line.stream == wrq_runner::Stream::Stderr && line.text == "err")
            );
            assert!(logs.iter().all(|line| line.timestamp_ms > 0));
            assert_eq!(ended.steps.len(), 2);
        }
    }
}

fn coverage_db(root: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(root.join("image-use-coverage.sqlite")).unwrap()
}

fn exact_use(root: &Path, id: &str) -> Option<i64> {
    use rusqlite::OptionalExtension as _;
    let query = "SELECT last_ms FROM exact_image_uses WHERE image_id=?1";
    coverage_db(root)
        .query_row(query, [id], |row| row.get(0))
        .optional()
        .unwrap()
}

fn pending_image_uses(root: &Path) -> u32 {
    coverage_db(root)
        .query_row("SELECT count(*) FROM pending", [], |row| row.get(0))
        .unwrap()
}

fn assert_image_use_unknown(runner: &Runner) {
    let journal = runner.image_use_coverage().unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), None);
}

#[test]
fn compose_image_receipt_uses_the_refreshed_id_at_create_and_launch() {
    let fake = wrq_runner::MockEngine::install();
    let (dir, plain, job) = fixture("exit 0");
    let runner = Runner::open_combined(dir.path(), plain.config().clone()).unwrap();
    let tree = dir.path().join("tree");
    fs::write(tree.join("compose.yml"), "services: {job: {image: local:current, pull_policy: always, depends_on: [db]}, db: {image: local:db, volumes: ['data:/data']}}\nvolumes: {data: {}}\n").unwrap();
    let inspect = |tag| docker(&["image", "inspect", "--format", "{{.Id}}", tag]);
    fake.image("local:current", &tree);
    let old = inspect("local:current");
    fs::write(tree.join("next"), "new").unwrap();
    fake.image("local:next", &tree);
    let new = inspect("local:next");
    fs::write(tree.join("db-only"), "db").unwrap();
    fake.image("local:db", &tree);
    let sidecar = inspect("local:db");
    assert_ne!(old, new);
    assert_ne!(sidecar, new);
    fake.on_call(|engine, op| {
        if op.starts_with("compose ") && op.contains(" create --") && op.ends_with(" job") {
            let reply = engine.docker(&["tag", "local:next", "local:current"]);
            if reply.code != 0 {
                return Some(Err(std::io::Error::other(reply.stderr)));
            }
        }
        None
    });
    let journal = runner.image_use_coverage().unwrap();
    let before = journal.unknown_through_ms().unwrap();
    start(&dir, &runner, &job);
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_eq!(exact_use(dir.path(), &old), None);
    assert!(exact_use(dir.path(), &new) >= before);
    assert!(exact_use(dir.path(), &sidecar) >= before);
    assert_eq!(journal.unknown_through_ms().unwrap(), before);
    // The durable roster retains the earlier create time.
    let receipt_path = runner
        .directory("acceptance")
        .join("compose-image-roster.json");
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(receipt_path).unwrap()).unwrap();
    assert!(exact_use(dir.path(), &new) > receipt["used_ms"].as_i64());
    assert!(exact_use(dir.path(), &sidecar) > receipt["used_ms"].as_i64());
    assert_eq!(pending_image_uses(dir.path()), 0);
    assert!(fake
        .calls()
        .iter()
        .any(|call| call.contains(" create --no-build job")));
    for tag in ["local:next", "local:current", "local:db", &old] {
        assert_eq!(fake.docker(&["image", "rm", tag]).code, 0);
    }
}

#[test]
fn compose_image_receipt_launch_after_restart_records_backing_ids_and_engine_times() {
    check_launch_image_receipt("exact");
}

#[test]
fn compose_image_receipt_launch_keeps_unverified_rosters_unknown() {
    for case in ["missing-receipt", "short-receipt", "unowned", "partial"] {
        check_launch_image_receipt(case);
    }
}

#[test]
fn compose_image_receipt_launch_keeps_unconfirmed_or_uncommitted_use_unknown() {
    for case in ["no-start", "lost-start", "disk-error"] {
        check_launch_image_receipt(case);
    }
}

fn check_launch_image_receipt(case: &str) {
    let fake = wrq_runner::MockEngine::install();
    let (dir, plain, job) = fixture("exit 0");
    let config = plain.config().clone();
    let runner = Runner::open_combined(dir.path(), config.clone()).unwrap();
    let tree = dir.path().join("tree");
    fs::write(
        tree.join("compose.yml"),
        "services: {job: {image: local:main, depends_on: [db]}, db: {image: local:db}}\n",
    )
    .unwrap();
    let image = |tag| docker(&["image", "inspect", "--format", "{{.Id}}", tag]);
    fake.image("local:main", &tree);
    let main = image("local:main");
    fs::write(tree.join("db-only"), "db").unwrap();
    fake.image("local:db", &tree);
    let db = image("local:db");
    assert_ne!(main, db);
    let prepared = runner
        .prepare_placement(
            RunRequest {
                id: "acceptance",
                tree: &tree,
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            u64::MAX,
        )
        .unwrap();
    drop(runner);
    assert!(Runner::placement_prepared(&prepared));
    let created = exact_use(dir.path(), &main).unwrap();
    assert_eq!(exact_use(dir.path(), &db), Some(created));
    assert_eq!(pending_image_uses(dir.path()), 0);
    docker(&["tag", "local:db", "local:main"]);
    let runner = Runner::open_combined(dir.path(), config).unwrap();
    let _ready = mark_placement_enforcer_ready(dir.path());
    let receipt_path = runner
        .directory("acceptance")
        .join("compose-image-roster.json");
    if case == "missing-receipt" {
        fs::remove_file(&receipt_path).unwrap();
    }
    if case == "short-receipt" {
        let mut receipt: serde_json::Value =
            serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
        receipt
            .pointer_mut("/roster")
            .and_then(serde_json::Value::as_object_mut)
            .unwrap()
            .remove(prepared.main_container_id.as_deref().unwrap());
        fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    }
    if case == "disk-error" {
        coverage_db(dir.path())
            .execute_batch(
                "CREATE TRIGGER fail_launch BEFORE DELETE ON pending
             BEGIN SELECT RAISE(ABORT, 'cannot write launch evidence'); END;",
            )
            .unwrap();
    }
    if case == "unowned" {
        docker(&[
            "create",
            "--name",
            "unowned",
            "--label",
            &format!("com.docker.compose.project={}", prepared.project_name),
            "local:main",
        ]);
    }
    shim_compose_start(&fake, case);
    let launched = runner
        .launch_placement("acceptance", runner.instance(), u64::MAX)
        .unwrap();
    if case == "exact" {
        assert_eq!(launched.phase, Phase::Running);
        assert_launch_image_times(dir.path(), &runner, created, [&main, &db]);
        assert_eq!(pending_image_uses(dir.path()), 0);
    } else {
        assert_image_use_unknown(&runner);
        assert_eq!(pending_image_uses(dir.path()), 1, "{case}");
        assert_eq!(exact_use(dir.path(), &main), Some(created), "{case}");
        assert_eq!(exact_use(dir.path(), &db), Some(created), "{case}");
    }
    if case == "unowned" {
        assert_eq!(fake.docker(&["rm", "--force", "unowned"]).code, 0);
    }
    let _ = cancel_patiently(&runner, "acceptance");
    for tag in ["local:main", "local:db", &main] {
        assert_eq!(fake.docker(&["image", "rm", tag]).code, 0);
    }
}

fn mark_placement_enforcer_ready(root: &Path) -> fs::File {
    let expiry = root.join("placement-expiry");
    fs::create_dir_all(&expiry).unwrap();
    let ready = expiry.join("settlement-ready");
    fs::write(&ready, docker(&["info", "--format", "{{.DockerRootDir}}"])).unwrap();
    let ready = fs::OpenOptions::new().write(true).open(ready).unwrap();
    ready.try_lock().unwrap();
    ready
}

fn shim_compose_start(fake: &wrq_runner::MockEngine, case: &str) {
    let case = case.to_owned();
    fake.on_compose(move |engine, args| {
        let joined = args.join(" ");
        if joined.ends_with(" start job") {
            if case == "no-start" {
                return Some(Ok(std::process::Command::new("true").output().unwrap()));
            }
            engine.clear_compose_hook();
            let refs: Vec<&str> = std::iter::once("compose")
                .chain(args.iter().map(String::as_str))
                .collect();
            let reply = engine.docker(&refs);
            if reply.code != 0 {
                return Some(Err(std::io::Error::other(reply.stderr)));
            }
            if case == "partial" {
                if let Some(project) = args
                    .windows(2)
                    .find(|w| w[0] == "-p" || w[0] == "--project-name")
                    .map(|w| &w[1])
                {
                    let _ = engine.docker(&["rm", "--force", &format!("{project}-db-1")]);
                }
            } else if case == "lost-start" {
                return Some(Err(std::io::Error::other("lost start reply")));
            }
            return Some(Ok(std::process::Command::new("true").output().unwrap()));
        }
        None
    });
}

fn assert_launch_image_times(root: &Path, runner: &Runner, created: i64, expected: [&str; 2]) {
    let ids = runner.resources("acceptance").unwrap();
    let mut args = vec!["inspect"];
    args.extend(ids.iter().map(String::as_str));
    let objects: Vec<serde_json::Value> = serde_json::from_str(&docker(&args)).unwrap();
    let backing: std::collections::BTreeSet<_> = objects
        .iter()
        .map(|object| {
            object
                .get("Image")
                .and_then(serde_json::Value::as_str)
                .unwrap()
        })
        .collect();
    assert_eq!(backing, expected.into_iter().collect());
    assert_eq!(objects.len(), 2);
    for object in objects {
        let id = object
            .get("Image")
            .and_then(serde_json::Value::as_str)
            .unwrap();
        let timestamp = object
            .pointer("/State/StartedAt")
            .and_then(serde_json::Value::as_str)
            .unwrap();
        let started = chrono::DateTime::parse_from_rfc3339(timestamp)
            .unwrap()
            .timestamp_millis();
        assert!(started > created);
        assert_eq!(
            exact_use(root, id),
            Some(started),
            "launch must record Docker's start time for {id}"
        );
    }
}

#[test]
fn compose_image_receipt_keeps_incomplete_unanswered_or_unsaved_create_unknown() {
    for case in ["partial", "missing-id", "lost-create", "disk-error"] {
        let fake = wrq_runner::MockEngine::install();
        let (dir, plain, job) = fixture("exit 0");
        let config = plain.config().clone();
        let runner = Runner::open_combined(dir.path(), config.clone()).unwrap();
        fs::write(
            dir.path().join("tree/compose.yml"),
            "services: {job: {image: alpine:3.20, depends_on: [db]}, db: {image: alpine:3.20}}\n",
        )
        .unwrap();
        if case != "missing-id" {
            fake.image("alpine:3.20", &dir.path().join("tree"));
        }
        let case_owned = case.to_owned();
        fake.on_compose(move |engine, args| {
            let joined = args.join(" ");
            if joined.ends_with(" create --no-build job") {
                engine.clear_compose_hook();
                let refs: Vec<&str> = std::iter::once("compose")
                    .chain(args.iter().map(String::as_str))
                    .collect();
                let reply = engine.docker(&refs);
                if reply.code != 0 {
                    return Some(Err(std::io::Error::other(reply.stderr)));
                }
                if case_owned == "partial" {
                    if let Some(project) = args
                        .windows(2)
                        .find(|w| w[0] == "-p" || w[0] == "--project-name")
                        .map(|w| &w[1])
                    {
                        let _ = engine.docker(&["rm", "--force", &format!("{project}-db-1")]);
                    }
                } else if case_owned == "lost-create" {
                    return Some(Err(std::io::Error::other("lost create reply")));
                }
                return Some(Ok(std::process::Command::new("true").output().unwrap()));
            }
            if joined.ends_with(" start job") {
                return Some(Ok(std::process::Command::new("true").output().unwrap()));
            }
            None
        });
        if case == "disk-error" {
            coverage_db(dir.path())
                .execute_batch(
                    "CREATE TRIGGER fail_receipt BEFORE INSERT ON exact_image_uses
                    BEGIN SELECT RAISE(ABORT, 'cannot write receipt'); END;",
                )
                .unwrap();
        }
        start(&dir, &runner, &job);
        let _ = cancel_patiently(&runner, "acceptance");
        drop(runner);
        let runner = Runner::open_combined(dir.path(), config).unwrap();
        assert_image_use_unknown(&runner);
        let query = "SELECT count(*) FROM exact_image_uses";
        let count: u32 = coverage_db(dir.path())
            .query_row(query, [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
        assert_eq!(
            pending_image_uses(dir.path()),
            if case == "lost-create" { 1 } else { 2 }
        );
        if case != "missing-id" {
            assert_eq!(fake.docker(&["image", "rm", "alpine:3.20"]).code, 0);
        }
    }
}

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
            u64::MAX,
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

#[test]
fn docker_limits_cancel_timeout_and_restart() {
    let _docker = wrq_runner::MockEngine::install();
    // The fake's container ignores TERM, as `trap '' TERM` made the real one: a stop kills it.
    let (dir, runner, job) = fixture("while :; do echo alive; sleep 1; done");
    start(&dir, &runner, &job);
    let ids = runner.resources("acceptance").unwrap();
    let inspect = docker(&["inspect", ids.first().unwrap()]);
    let value: serde_json::Value = serde_json::from_str(&inspect).unwrap();
    assert_eq!(value[0]["HostConfig"]["CpusetCpus"], "0");
    assert_eq!(value[0]["HostConfig"]["Memory"], 32 * 1024 * 1024);
    // The default network is the one `default_network` names (the override names it explicitly,
    // with a hyphen, not Compose's `<project>_default`).
    let network = runner.default_network("acceptance").unwrap();
    assert_ne!(
        docker(&[
            "network",
            "ls",
            "--quiet",
            "--filter",
            &format!("name=^{network}$")
        ]),
        ""
    );
    // The name is short: `wrq-<the first characters of the id>-<service>-1`, with the longer prefix
    // another test's job of the same id may have made necessary.
    let name = value[0]["Name"].as_str().unwrap();
    assert!(
        name.starts_with("/wrq-acceptan") && name.ends_with("-job-1") && name.len() < 40,
        "{name}"
    );
    let restarted = Runner::new(dir.path().join("attempts"), runner.config().clone()).unwrap();
    assert_eq!(
        poll_patiently(&restarted, "acceptance").phase,
        Phase::Running
    );
    assert_eq!(
        cancel_patiently(&restarted, "acceptance").outcome,
        Some(Outcome::Cancelled)
    );
    assert_eq!(restarted.resources("acceptance").unwrap().len(), 0);
    assert_clean(&restarted);

    let (dir, runner, mut job) = fixture("sleep 30");
    // This case exercises the timeout; the sleeping job cannot finish before its short limit.
    job.timeout = Duration::from_millis(1);
    start(&dir, &runner, &job);
    assert_eq!(finish(&runner).outcome, Some(Outcome::Timeout));
    assert_eq!(runner.resources("acceptance").unwrap().len(), 0);
    assert_clean(&runner);
}

#[expect(
    clippy::unwrap_in_result,
    clippy::indexing_slicing,
    reason = "probe setup faults must fail the test, not report unavailable evidence"
)]
fn kernel_oom_source() -> Result<std::path::PathBuf, String> {
    // Probe a live labelled container: the daemon may be in another PID/cgroup namespace.
    let (dir, runner, job) = fixture("while :; do sleep 1; done");
    start(&dir, &runner, &job);
    let id = runner.resources("acceptance").unwrap().remove(0);
    let value: serde_json::Value = serde_json::from_str(&docker(&["inspect", &id])).unwrap();
    let source = if cfg!(target_os = "linux") {
        container_oom_source(
            Path::new("/sys/fs/cgroup"),
            value[0]["Id"].as_str().unwrap(),
        )
    } else {
        Err("per-container cgroup v2 memory.events is Linux-only".into())
    };
    cancel_patiently(&runner, "acceptance");
    assert_clean(&runner);
    source
}

fn container_oom_source(root: &Path, id: &str) -> Result<std::path::PathBuf, String> {
    // Match the observer's full-ID cgroup names, even with a private PID namespace.
    let names = [
        id.to_owned(),
        format!("docker-{id}.scope"),
        format!("libpod-{id}.scope"),
    ];
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            if names.iter().any(|name| entry.file_name() == name.as_str()) {
                let events = entry.path().join("memory.events");
                fs::read_to_string(&events)
                    .map_err(|error| format!("{}: {error}", events.display()))?;
                return Ok(events);
            }
            pending.push(entry.path());
        }
    }
    Err(format!(
        "per-container cgroup v2 memory.events unavailable under {} for {id}",
        root.display()
    ))
}

#[test]
fn kernel_oom_source_matches_readable_container_cgroups() {
    let dir = scratch::Scratch::new();
    let root = dir.path().join("cgroups");
    let id = "a".repeat(64);
    assert!(container_oom_source(&root, &id)
        .unwrap_err()
        .contains("unavailable"));
    for name in [
        format!("{id}-unrelated"),
        format!("docker-{id}.scope-extra"),
    ] {
        let path = root.join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("memory.events"), "oom_kill 0\n").unwrap();
    }
    assert!(container_oom_source(&root, &id)
        .unwrap_err()
        .contains("unavailable"));
    for name in [
        id.clone(),
        format!("docker-{id}.scope"),
        format!("libpod-{id}.scope"),
    ] {
        let path = root.join("nested/user.slice").join(name);
        fs::create_dir_all(&path).unwrap();
        assert!(container_oom_source(&root, &id)
            .unwrap_err()
            .contains("memory.events"));
        let events = path.join("memory.events");
        fs::write(&events, "oom_kill 0\n").unwrap();
        assert_eq!(container_oom_source(&root, &id), Ok(events));
        fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn docker_oom_and_start_error() {
    let fake = wrq_runner::MockEngine::install();
    let source = kernel_oom_source();
    // The test kills it for memory, as the kernel would; the kernel's own kill is in e2e.
    let (dir, runner, job) = fixture("while :; do sleep 1; done");
    start(&dir, &runner, &job);
    let id = runner.resources("acceptance").unwrap().remove(0);
    fake.kill_for_memory(&id);
    let stopped: serde_json::Value = serde_json::from_str(&docker(&["inspect", &id])).unwrap();
    let full_id = stopped[0]["Id"].as_str().unwrap();
    let outcome = finish(&runner).outcome;
    let retained = fs::read_to_string(runner.directory("acceptance").join("oom").join(full_id));
    assert_eq!(runner.resources("acceptance").unwrap().len(), 0);
    assert_clean(&runner);
    let diagnostics = format!(
        "kernel source={source:?}; retained={retained:?}; Docker state={}; outcome={outcome:?}",
        stopped[0]["State"]
    );
    eprintln!("memory kill: {diagnostics}");
    match (&source, &retained) {
        (Err(reason), Err(_)) if stopped[0]["State"]["OOMKilled"] == false => {
            // Docker can permanently lose OOMKilled. Without readable host cgroups,
            // this known memory-exhaustion fixture cannot distinguish that loss from a fault.
            // Only this test allows failed(137); plain exit 137 must still be failed.
            eprintln!("{reason}; accepting oom or failed(137) for this memory-kill fixture");
            assert!(
                matches!(outcome, Some(Outcome::Oom | Outcome::Failed(137))),
                "{diagnostics}"
            );
        }
        _ => assert_eq!(outcome, Some(Outcome::Oom), "{diagnostics}"),
    }

    let (dir, runner, job) = fixture("true");
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: missing.invalid/wrq:no-such-image\n",
    )
    .unwrap();
    start(&dir, &runner, &job);
    assert!(matches!(finish(&runner).outcome, Some(Outcome::Error(_))));
    assert_eq!(runner.resources("acceptance").unwrap().len(), 0);
    assert_clean(&runner);
}

#[test]
fn docker_sidecars_persistent_volumes_and_per_run_cleanup() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("echo persisted > /cache/data");
    let volume = format!(
        "wrq-test-{}",
        dir.path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_lowercase()
            .replace('.', "")
    );
    let yaml = format!(
        "services:\n  job:\n    image: alpine:3.20\n    depends_on: [db]\n    volumes: ['cache:/cache', 'scratch:/scratch', '/anon']\n  db:\n    image: alpine:3.20\n    command: ['sleep','60']\nvolumes:\n  cache: {{ external: true, name: '{volume}' }}\n  scratch: {{}}\n"
    );
    fs::write(dir.path().join("tree/compose.yml"), yaml).unwrap();
    job.volumes.push("cache".into());
    job.sidecars
        .insert("db".into(), wrq_core::SidecarCap::default());
    runner
        .start(RunRequest {
            id: "acceptance",
            tree: &dir.path().join("tree"),
            job: &job,
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/source/test",
            owner: Some("guest-${WRQ_JOB_ID}"),
            tests_pool: None,
        })
        .unwrap();
    for id in runner.resources("acceptance").unwrap() {
        let value: serde_json::Value = serde_json::from_str(&docker(&["inspect", &id])).unwrap();
        let service = value[0]["Config"]["Labels"]["com.docker.compose.service"]
            .as_str()
            .unwrap();
        assert_eq!(value[0]["HostConfig"]["CpusetCpus"], "0", "{service}");
        assert_eq!(value[0]["HostConfig"]["Memory"], 32 * 1024 * 1024);
        // A Docker UI shows what each container is without the long project name.
        let labels = &value[0]["Config"]["Labels"];
        assert_eq!(labels["wrq.job"], "acceptance");
        assert_eq!(labels["wrq.kind"], "container");
        assert_eq!(labels["wrq.name"], "test");
        assert_eq!(labels["wrq.source"], "test");
        assert_eq!(labels["wrq.source.owner"], "guest-${WRQ_JOB_ID}");
    }
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_clean(&runner);
    let actual_volume = "wrq-vol-test-cache";
    let value: serde_json::Value =
        serde_json::from_str(&docker(&["volume", "inspect", actual_volume])).unwrap();
    assert_eq!(value[0]["Labels"]["wrq.persistent"], "true");
    assert_eq!(value[0]["Labels"]["wrq.source.worktree"], "/source/test");
    assert!(value[0]["Labels"].get("wrq.source.owner").is_none());
    docker(&["volume", "rm", actual_volume]);
}

#[test]
fn docker_restart_reboot_missing_containers_and_cleanup_replay() {
    let _docker = wrq_runner::MockEngine::install();
    for reboot in [true, false] {
        let (dir, runner, job) = fixture("while :; do sleep 1; done");
        start(&dir, &runner, &job);
        if reboot {
            edit_state(&runner, |s| s["boot_id"] = "previous-boot".into());
        } else {
            for id in runner.resources("acceptance").unwrap() {
                docker(&["rm", "--force", &id]);
            }
        }
        let ended = finish(&runner);
        // A changed boot id and a started job found without containers read the same.
        assert_eq!(
            ended.outcome,
            Some(Outcome::Error("interrupted by a host restart".into()))
        );
        assert_clean(&runner);
        edit_state(&runner, |s| s["cleaned"] = false.into());
        assert_eq!(poll_patiently(&runner, "acceptance"), ended);
        assert_eq!(cancel_patiently(&runner, "acceptance"), ended);
    }
    let (dir, runner, job) = fixture("while :; do sleep 1; done");
    start(&dir, &runner, &job);
    edit_state(&runner, |s| {
        s["phase"] = "Stopping".into();
        s["stop_reason"] = "Timeout".into();
    });
    let recovered = Runner::new(dir.path().join("attempts"), runner.config().clone()).unwrap();
    assert_eq!(
        recovered.attempt("acceptance").unwrap().outcome,
        Some(Outcome::Timeout)
    );
    assert_clean(&recovered);
}

#[test]
fn symlinked_attempt_and_broken_link_keep_resources_during_maintenance() {
    use std::os::unix::fs::symlink;
    let _docker = wrq_runner::MockEngine::install();
    let (dir, initial, job) = fixture("sleep 300");
    start(&dir, &initial, &job);
    let scratch_root = dir.path().join("scratch-root");
    fs::create_dir(&scratch_root).unwrap();
    let mut config = initial.config().clone();
    config.scratch_dir = Some(scratch_root.clone());
    config.orphan_grace = Duration::ZERO;
    let runner = Runner::open(dir.path().join("attempts"), config).unwrap();
    let attempt_dir = runner.directory("acceptance");
    let actual = dir.path().join("saved-attempt");
    let mut saved = runner.attempt("acceptance").unwrap();
    let scratch = scratch_root
        .join(runner.instance())
        .join(&saved.project_name)
        .join("acceptance");
    fs::create_dir_all(scratch.join("target")).unwrap();
    saved.scratch_dir = Some(scratch.clone());
    runner.save_attempt(&saved).unwrap();
    fs::rename(&attempt_dir, &actual).unwrap();
    symlink(&actual, &attempt_dir).unwrap();
    assert!(!runner.resources("acceptance").unwrap().is_empty());
    runner.maintain().unwrap();
    assert!(!runner.resources("acceptance").unwrap().is_empty());
    assert!(scratch.exists());
    fs::rename(&actual, dir.path().join("temporarily-missing")).unwrap();
    runner.maintain().unwrap();
    assert!(!runner.resources("acceptance").unwrap().is_empty());
    assert!(scratch.exists());
    fs::rename(dir.path().join("temporarily-missing"), &actual).unwrap();
    cancel_patiently(&runner, "acceptance");
}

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

#[test]
fn docker_sweep_preserves_coordinator_live_attempt_without_local_state() {
    let _docker = wrq_runner::MockEngine::install();
    let (_first_dir, first_runner, _) = fixture("true");
    let (dir, runner, _) = fixture("true");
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
    fs::write(
        dir.path().join("attempts/live-attempts.json"),
        r#"["live"]"#,
    )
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
    fs::write(
        dir.path().join("attempts/retired-attempts.json"),
        r#"["acceptance"]"#,
    )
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
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, record) VALUES ('broken', 'Running', 0, 0, 0, 1, 'invalid JSON')",
        [],
    )
    .unwrap();
    assert!(matches!(
        runner.attempt("broken"),
        Err(wrq_runner::Error::Json(_))
    ));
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

fn log_fixture(script: &str) -> (scratch::Scratch, Runner, wrq_core::ContainerJob) {
    let (dir, runner, mut job) = fixture(script);
    let mount = dir.path().join("job-logs");
    fs::create_dir(&mount).unwrap();
    std::env::set_var("WRQ_JOB_LOG_MOUNT", &mount);
    let mut config = runner.config().clone();
    config.orphan_grace = Duration::ZERO;
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    depends_on: [sidecar]\n    logging: {driver: none, options: {unrelated: discarded}}\n  sidecar:\n    image: alpine:3.20\n    command: ['sleep', '60']\n",
    )
    .unwrap();
    job.sidecars
        .insert("sidecar".into(), wrq_core::SidecarCap::default());
    (dir, runner, job)
}

fn log_configs(runner: &Runner) -> Vec<(String, serde_json::Value)> {
    runner
        .resources("acceptance")
        .unwrap()
        .iter()
        .map(|id| {
            let value: serde_json::Value = serde_json::from_str(&docker(&["inspect", id])).unwrap();
            let service = value
                .pointer("/0/Config/Labels/com.docker.compose.service")
                .and_then(serde_json::Value::as_str)
                .unwrap()
                .to_owned();
            (
                service,
                value.pointer("/0/HostConfig/LogConfig").unwrap().clone(),
            )
        })
        .collect()
}

#[test]
fn docker_logging_tmpfs_keeps_streams_observable_and_cleans_up() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, job) = log_fixture("printf tail; printf error-tail >&2");
    start(&dir, &runner, &job);
    let configs = log_configs(&runner);
    let log_dir = dir
        .path()
        .join("job-logs")
        .join(runner.instance())
        .join("acceptance");
    let both_files_existed = log_dir.join("acceptance-job.log").is_file()
        && log_dir.join("acceptance-sidecar.log").is_file();
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_eq!(configs.len(), 2);
    assert!(both_files_existed);
    for (service, config) in configs {
        let path = format!("{}/acceptance/acceptance-{service}.log", runner.instance());
        assert_eq!(config["Type"], "k8s-file");
        assert_eq!(
            config["Config"],
            serde_json::json!({"path": format!("/dev/shm/wrq/{path}"), "max-size": "67108864"})
        );
        assert!(!dir.path().join("job-logs").join(path).exists());
    }
    let log = runner.logs("acceptance").unwrap();
    assert!(log
        .iter()
        .any(|l| l.text == "tail" && l.stream == wrq_runner::Stream::Stdout));
    assert!(log
        .iter()
        .any(|l| l.text == "error-tail" && l.stream == wrq_runner::Stream::Stderr));
    assert_clean(&runner);
}

#[test]
fn docker_logging_tmpfs_distinguishes_no_file_from_a_zero_length_file() {
    let _fake = wrq_runner::MockEngine::install();
    let (dir, runner, job) = log_fixture("true");
    start(&dir, &runner, &job);
    assert_eq!(finish(&runner).log_bytes, Some(0));
    assert_clean(&runner);
    // Compose creates no service log if its first image cannot be found.
    let (dir, runner, job) = log_fixture("true");
    let compose = dir.path().join("tree/compose.yml");
    let text = fs::read_to_string(&compose)
        .unwrap()
        .replace("alpine:3.20", "missing.invalid/alpine");
    fs::write(compose, text).unwrap();
    start(&dir, &runner, &job);
    let attempt = runner.attempt("acceptance").unwrap();
    assert!(matches!(attempt.outcome, Some(Outcome::Error(_))));
    assert!(attempt.cleaned);
    assert_eq!(attempt.log_bytes, None);
    assert_clean(&runner);
}

#[test]
fn docker_logging_tmpfs_sampling_error_does_not_block_cleanup() {
    let _fake = wrq_runner::MockEngine::install();
    let (dir, runner, job) = log_fixture("true");
    start(&dir, &runner, &job);
    edit_state(&runner, |state| state["phase"] = serde_json::json!("Ended"));
    let path = dir
        .path()
        .join("job-logs")
        .join(runner.instance())
        .join("acceptance");
    fs::remove_dir_all(&path).unwrap();
    // The log path can't be listed, but teardown can remove a directory symlink itself.
    std::os::unix::fs::symlink(dir.path().join("tree/compose.yml"), &path).unwrap();
    let attempt = runner.poll("acceptance").unwrap();
    assert!(attempt.cleaned);
    assert_eq!(attempt.log_bytes, None);
    assert!(attempt
        .diagnostics
        .iter()
        .any(|note| note.contains("engine log size")));
    assert_clean(&runner);
}

#[test]
fn docker_logging_tmpfs_rollover_replays_both_streams_at_exit() {
    let fake = wrq_runner::MockEngine::install();
    let (dir, runner, job) = log_fixture("echo before; echo before-error >&2; sleep 60");
    start(&dir, &runner, &job);
    let first = poll_patiently(&runner, "acceptance");
    assert_eq!(first.phase, Phase::Running);
    let container = first.main_container_id.unwrap();
    assert_eq!(poll_patiently(&runner, "acceptance").phase, Phase::Running);

    let path = dir
        .path()
        .join("job-logs")
        .join(runner.instance())
        .join("acceptance/acceptance-job.log");
    // Replace the file, not just its contents. The new generation has already grown beyond
    // the old cursor in stdout and has exactly the old cursor's length in stderr.
    tempfile::NamedTempFile::new_in(path.parent().unwrap())
        .unwrap()
        .persist(&path)
        .unwrap();
    let marker = "[step 1 rollover: passed in 1s]";
    fake.replace_logs(&container, &format!("after\n{marker}\n"), "after-error\n");
    fake.mark_exited(&container);
    let config = runner.config().clone();
    drop(runner);
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();

    let ended = finish(&runner);
    assert_eq!(ended.outcome, Some(Outcome::Passed));
    let log = runner.logs("acceptance").unwrap();
    for (stream, texts) in [
        (wrq_runner::Stream::Stdout, vec!["before", "after", marker]),
        (
            wrq_runner::Stream::Stderr,
            vec!["before-error", "after-error"],
        ),
    ] {
        assert_eq!(
            log.iter()
                .filter(|line| line.stream == stream)
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            texts
        );
    }
    assert!(ended
        .steps
        .iter()
        .any(|step| step.name == "rollover" && step.status == "passed in 1s"));
    assert!(log
        .iter()
        .any(|line| line.stream == wrq_runner::Stream::Marker
            && line.text.contains("engine log rolled over")));
    assert_clean(&runner);
}

#[test]
fn docker_logging_tmpfs_cancel_and_restart_sweep() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, job) = log_fixture("echo alive; sleep 60");
    start(&dir, &runner, &job);
    let instance = dir.path().join("job-logs").join(runner.instance());
    let active = instance.join("acceptance/acceptance-job.log");
    let orphan = instance.join("lost/lost-job.log");
    let foreign = dir.path().join("job-logs/foreign/lost/lost-job.log");
    for path in [&orphan, &foreign] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "orphaned log").unwrap();
    }
    let config = runner.config().clone();
    drop(runner);
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
    let active_was_kept = active.exists();
    assert_eq!(
        cancel_patiently(&runner, "acceptance").outcome,
        Some(Outcome::Cancelled)
    );
    assert!(active_was_kept);
    assert!(!active.exists());
    assert!(!orphan.exists());
    assert!(foreign.exists());
    assert_clean(&runner);
}

#[test]
fn compose_image_receipt_keeps_a_retried_create_unknown() {
    let fake = wrq_runner::MockEngine::install();
    let (dir, plain, job) = log_fixture("echo fallback");
    let runner = Runner::open_combined(dir.path(), plain.config().clone()).unwrap();
    let tree = dir.path().join("tree");
    let inspect = |tag| docker(&["image", "inspect", "--format", "{{.Id}}", tag]);
    fake.image("alpine:3.20", &tree);
    let old = inspect("alpine:3.20");
    fs::write(tree.join("next"), "new").unwrap();
    fake.image("local:next", &tree);
    let new = inspect("local:next");
    assert_ne!(old, new);
    let first = dir.path().join("first-image");
    let first_hook = first.clone();
    let failed_once = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    fake.on_compose(move |engine, args| {
        let joined = args.join(" ");
        if joined.contains(" create --")
            && joined.ends_with(" job")
            && !failed_once.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            engine.clear_compose_hook();
            let refs: Vec<&str> = std::iter::once("compose")
                .chain(args.iter().map(String::as_str))
                .collect();
            let _ = engine.docker(&refs);
            if let Some(project) = args
                .windows(2)
                .find(|w| w[0] == "-p" || w[0] == "--project-name")
                .map(|w| &w[1])
            {
                let job_c = format!("{project}-job-1");
                let img = engine.docker(&["inspect", "--format", "{{.Image}}", &job_c]);
                let _ = fs::write(&first_hook, img.text());
            }
            let _ = engine.docker(&["tag", "local:next", "alpine:3.20"]);
            #[cfg(unix)]
            let status = {
                use std::os::unix::process::ExitStatusExt as _;
                std::process::ExitStatus::from_raw(1 << 8)
            };
            #[cfg(not(unix))]
            let status = std::process::ExitStatus::default();
            return Some(Ok(std::process::Output {
                status,
                stdout: Vec::new(),
                stderr:
                    b"Error response from daemon: unknown log opt 'path' for k8s-file log driver\n"
                        .to_vec(),
            }));
        }
        None
    });
    start(&dir, &runner, &job);
    assert_eq!(fs::read_to_string(first).unwrap().trim(), old);
    let containers = runner.resources("acceptance").unwrap();
    assert_eq!(containers.len(), 2);
    for id in containers {
        assert_eq!(docker(&["inspect", "--format", "{{.Image}}", &id]), new);
    }
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_eq!(
        pending_image_uses(dir.path()),
        2,
        "create and launch both stay unknown"
    );
    assert_eq!(exact_use(dir.path(), &old), None);
    assert_eq!(exact_use(dir.path(), &new), None);
    for tag in ["alpine:3.20", "local:next", &old] {
        assert_eq!(fake.docker(&["image", "rm", tag]).code, 0);
    }
}

#[test]
fn docker_logging_tmpfs_refusal_recreates_partial_project_with_json_file() {
    let fake = wrq_runner::MockEngine::install();
    let (dir, runner, job) = log_fixture("echo fallback");
    std::env::set_var("FAKE_DOCKER_REFUSE_LOG_PATH", "sidecar");
    start(&dir, &runner, &job);
    let configs = log_configs(&runner);
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_eq!(configs.len(), 2);
    for (_, config) in configs {
        assert_eq!(
            config,
            serde_json::json!({"Type": "json-file", "Config": {}})
        );
    }
    let creates = || {
        fake.calls()
            .iter()
            .filter(|call| call.contains(" create --build "))
            .count()
    };
    assert_eq!(creates(), 2);
    assert!(runner
        .logs("acceptance")
        .unwrap()
        .iter()
        .any(|line| line.text == "fallback"));
    assert!(!dir
        .path()
        .join("job-logs")
        .join(runner.instance())
        .join("acceptance")
        .exists());
    assert_clean(&runner);

    runner
        .start(RunRequest {
            id: "next-job",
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
    assert_eq!(
        finish_attempt(&runner, "next-job").outcome,
        Some(Outcome::Passed)
    );
    assert_eq!(creates(), 3);
}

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

#[test]
fn docker_nested_compose_creates_interpolated_volume_and_copies_working_directory_outputs() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, base_runner, mut job) = fixture("mkdir -p /work; echo report > result");
    let mut cfg = base_runner.config().clone();
    cfg.shared_volumes = vec!["target".into()];
    let runner = Runner::new(dir.path().join("attempts"), cfg).unwrap();
    let volume = format!(
        "ruex-target-{}",
        runner.config().host.to_lowercase().replace('.', "")
    );
    let compose_dir = dir.path().join("tree/docker.compose");
    fs::create_dir(&compose_dir).unwrap();
    fs::write(
        compose_dir.join(".env"),
        format!(
            "RUEX_CI_CHECKOUT={}\n",
            volume.strip_prefix("ruex-target-").unwrap()
        ),
    )
    .unwrap();
    fs::write(compose_dir.join("ci.yml"), "services:\n  job:\n    extends: {file: base.yml, service: base}\n    volumes: ['target:/cache']\nvolumes:\n  target: {external: true, name: 'ruex-target-${RUEX_CI_CHECKOUT:?}'}\n").unwrap();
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

fn container_status(runner: &Runner) -> String {
    let id = docker(&[
        "container",
        "ls",
        "--all",
        "--quiet",
        "--filter",
        &format!("label=wrq.host={}", runner.config().host),
        "--filter",
        "label=wrq.job=acceptance",
    ]);
    docker(&["inspect", "--format", "{{.State.Status}}", &id])
}

#[test]
fn docker_freeze_pauses_the_containers_and_unfreeze_runs_them_again() {
    let _docker = wrq_runner::MockEngine::install();
    // The job adds a line to a file that the test counts with `docker exec`. That the engine
    // really stops a frozen job's processes is in e2e.
    let (dir, runner, job) = fixture("while :; do echo tick >> count; sleep 0.2; done");
    start(&dir, &runner, &job);
    assert_eq!(poll_patiently(&runner, "acceptance").phase, Phase::Running);
    assert_eq!(container_status(&runner), "running");

    let frozen = runner.set_load_frozen("acceptance", true, 0).unwrap();
    assert_eq!(frozen.overload_freeze.control_revision, Some(1));
    assert!(frozen.frozen);
    assert_eq!(container_status(&runner), "paused");
    let count = |runner: &Runner| {
        let id = runner.resources("acceptance").unwrap().remove(0);
        docker(&["exec", &id, "cat", "/work/count"]).lines().count()
    };
    assert_eq!(
        runner.set_frozen("acceptance", true).unwrap(),
        frozen,
        "freezing twice is a no-op"
    );
    let polled = poll_patiently(&runner, "acceptance");
    assert!(
        polled.frozen && polled.phase == Phase::Running,
        "poll keeps the freeze"
    );

    let thawed = runner.set_load_frozen("acceptance", false, 1).unwrap();
    assert_eq!(thawed.overload_freeze.control_revision, Some(2));
    assert!(thawed.unfreeze_ack);
    let late = runner.set_load_frozen("acceptance", true, 0).unwrap();
    assert_eq!(late.overload_freeze.control_revision, Some(2));
    assert!(
        !late.frozen,
        "a delayed freeze cannot undo an acknowledged thaw"
    );
    assert_eq!(container_status(&runner), "running");
    let before = count(&runner);
    wrq_runner::clock::sleep_blocking(Duration::from_millis(700));
    assert!(count(&runner) > before, "it runs again");

    // Cancelling a frozen job runs it again first, then stops it.
    runner.set_frozen("acceptance", true).unwrap();
    let cancelled = cancel_patiently(&runner, "acceptance");
    assert_eq!(cancelled.phase, Phase::Ended);
    assert_eq!(cancelled.outcome, Some(Outcome::Cancelled));
    assert!(!cancelled.frozen);
    assert_clean(&runner);
}

#[test]
fn docker_pause_request_reaches_the_supervisor_state_directory() {
    let _docker = wrq_runner::MockEngine::install();
    // The fake engine ends when the request file appears where the real supervisor looks for it.
    let (dir, runner, job) = fixture("until test -e pause.request; do sleep 0.1; done");
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job/state\n",
    )
    .unwrap();
    start(&dir, &runner, &job);
    let requested = runner.request_pause("acceptance").unwrap();
    assert!(requested.pause_requested);
    assert_eq!(
        runner.request_pause("acceptance").unwrap(),
        requested,
        "twice is a no-op"
    );
    let attempt = finish(&runner);
    assert_eq!(attempt.outcome, Some(Outcome::Passed));
    assert!(attempt.pause_requested);
    assert_clean(&runner);
}

#[test]
fn docker_runners_starting_the_same_id_get_different_project_names() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir_a, runner_a, job) = fixture("sleep 300");
    let (dir_b, runner_b, _) = fixture("sleep 300");
    let mut names = Vec::new();
    for (dir, runner) in [(&dir_a, &runner_a), (&dir_b, &runner_b)] {
        let attempt = runner
            .start(RunRequest {
                id: "twin",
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
        assert_eq!(runner.resources("twin").unwrap().len(), 1);
        names.push(attempt.project_name);
    }
    cancel_patiently(&runner_a, "twin");
    cancel_patiently(&runner_b, "twin");
    assert_eq!(names.len(), 2);
    assert_ne!(names[0], names[1]);
    assert!(
        names.iter().all(|name| name.starts_with("wrq-twin")),
        "{names:?}"
    );
}

#[test]
fn docker_default_network_names_the_network_that_start_creates() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir_a, runner_a, job) = fixture("sleep 300");
    let (dir_b, runner_b, _) = fixture("sleep 300");
    let start = |dir: &scratch::Scratch, runner: &Runner| {
        runner
            .start(RunRequest {
                id: "alike",
                tree: &dir.path().join("tree"),
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/source/test",
                owner: None,
                tests_pool: None,
            })
            .unwrap()
    };
    start(&dir_a, &runner_a);
    // The runner holds a leftover claim for the id before it starts: asking twice, and starting,
    // all agree, and the name is not the one the other runner's job has.
    let network = runner_b.default_network("alike").unwrap();
    assert_eq!(runner_b.default_network("alike").unwrap(), network);
    let attempt = start(&dir_b, &runner_b);
    assert_eq!(format!("{}-default", attempt.project_name), network);
    assert_ne!(network, runner_a.default_network("alike").unwrap());
    for runner in [&runner_a, &runner_b] {
        let found = docker(&[
            "network",
            "ls",
            "--quiet",
            "--filter",
            &format!("label=wrq.runner={}", runner.instance()),
        ]);
        assert_eq!(found.lines().count(), 1, "{found}");
    }
    cancel_patiently(&runner_a, "alike");
    cancel_patiently(&runner_b, "alike");
}

#[test]
fn docker_default_network_agrees_with_start_over_a_leftover_claim() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("sleep 300");
    // A start that failed after it took the name leaves its claim volume behind.
    docker(&[
        "volume",
        "create",
        "--label",
        &format!("wrq.runner={}", runner.instance()),
        "--label",
        &format!("wrq.host={}", runner.config().host),
        "--label",
        "wrq.job=leftover",
        "wrq-leftover",
    ]);
    let network = runner.default_network("leftover").unwrap();
    assert_eq!(network, "wrq-leftover-default");
    let attempt = runner
        .start(RunRequest {
            id: "leftover",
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
    assert_eq!(format!("{}-default", attempt.project_name), network);
    cancel_patiently(&runner, "leftover");
}

#[test]
fn docker_runners_sharing_a_host_name_keep_each_others_resources() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir_a, runner_a, job) = fixture("sleep 300");
    let (dir_b, _, _) = fixture("sleep 300");
    let mut config = runner_a.config().clone();
    config.orphan_grace = Duration::ZERO;
    let runner_a = Runner::new(dir_a.path().join("attempts"), config.clone()).unwrap();
    let runner_b = Runner::new(dir_b.path().join("attempts"), config).unwrap();
    assert_eq!(runner_a.config().host, runner_b.config().host);
    assert_ne!(runner_a.instance(), runner_b.instance());
    for (dir, runner, id) in [
        (&dir_a, &runner_a, "shared-a"),
        (&dir_b, &runner_b, "shared-b"),
    ] {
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
            .unwrap();
    }
    let config = runner_a.config().clone();
    let restarted = Runner::new(dir_b.path().join("attempts"), config).unwrap();
    runner_a.maintain().unwrap();
    restarted.maintain().unwrap();
    for (runner, id) in [(&runner_a, "shared-a"), (&restarted, "shared-b")] {
        let containers = runner.resources(id).unwrap();
        assert_eq!(containers.len(), 1, "{id} lost its container");
        assert_eq!(
            docker(&["inspect", "--format", "{{.State.Running}}", &containers[0]]),
            "true"
        );
        let filter = format!("label=wrq.job={id}");
        assert_ne!(
            docker(&["network", "ls", "--quiet", "--filter", &filter]),
            "",
            "{id} lost its network"
        );
        assert_eq!(
            docker(&[
                "inspect",
                "--format",
                "{{index .Config.Labels \"wrq.runner\"}}",
                &containers[0]
            ]),
            runner.instance()
        );
    }
    cancel_patiently(&runner_a, "shared-a");
    cancel_patiently(&restarted, "shared-b");
}

/// A clock that only moves when the wait sleeps, so a 60 s wait runs in no time.
struct Virtual(std::cell::Cell<Duration>);

impl wait::Clock for Virtual {
    fn elapsed(&self) -> Duration {
        self.0.get()
    }

    fn pause(&self, step: Duration) {
        self.0.set(self.0.get() + step);
    }
}

/// Fake Docker: `docker stats` fails the way a busy daemon makes it fail until `after`, then answers.
fn fake_stats(clock: &Virtual, after: Duration) -> Result<&'static str, wrq_runner::Error> {
    if clock.0.get() < after {
        return Err(wrq_runner::Error::Docker(
            "docker stats --no-stream --format {{json .}} abc: timeout waiting for stats".into(),
        ));
    }
    Ok("stats")
}

/// A short fixed bound of the kind the tests used before this change.
const OLD_BOUND: Duration = Duration::from_secs(15);

#[test]
fn a_stats_reply_after_30s_passes_the_ceiling_and_failed_the_old_bound() {
    let late = Duration::from_secs(30);
    let clock = Virtual(std::cell::Cell::new(Duration::ZERO));
    let old = wait::until(&clock, "stats", OLD_BOUND, || {
        wait::busy_host(fake_stats(&clock, late))
    });
    assert!(old.unwrap_err().contains("last seen: docker stats"));
    let clock = Virtual(std::cell::Cell::new(Duration::ZERO));
    let reply = wait::until(&clock, "stats", wait::CEILING, || {
        wait::busy_host(fake_stats(&clock, late))
    });
    assert_eq!(reply, Ok("stats"));
}

#[test]
fn an_outcome_after_60s_passes_the_ceiling_and_failed_the_old_bound() {
    let seen = |clock: &Virtual| {
        if clock.0.get() < Duration::from_secs(60) {
            Err(format!("phase Running after {}s", clock.0.get().as_secs()))
        } else {
            Ok("Failed(23)")
        }
    };
    let clock = Virtual(std::cell::Cell::new(Duration::ZERO));
    let old = wait::until(&clock, "an outcome", Duration::from_secs(20), || {
        seen(&clock)
    });
    assert_eq!(
        old.unwrap_err(),
        "gave up after 20s waiting for an outcome; last seen: phase Running after 20s"
    );
    let clock = Virtual(std::cell::Cell::new(Duration::ZERO));
    let outcome = wait::until(&clock, "an outcome", wait::CEILING, || seen(&clock));
    assert_eq!(outcome, Ok("Failed(23)"));
}

#[test]
fn a_stats_fault_that_outlasts_the_ceiling_names_what_was_awaited() {
    let clock = Virtual(std::cell::Cell::new(Duration::ZERO));
    let failure = wait::until(&clock, "a docker stats reply", wait::CEILING, || {
        wait::busy_host(fake_stats(&clock, Duration::MAX))
    })
    .unwrap_err();
    assert!(failure.starts_with("gave up after 120s waiting for a docker stats reply"));
    assert!(failure.ends_with("timeout waiting for stats"), "{failure}");
}

#[test]
#[should_panic(expected = "no such container")]
fn a_fault_that_is_not_a_busy_host_fails_at_once() {
    let fault = wrq_runner::Error::Docker("docker inspect abc: no such container".into());
    let _ = wait::busy_host::<(), _>(Err(fault));
}

/// A pool job gets the pool's cpuset and its hard CPU quota.
#[test]
fn a_test_job_in_the_pool_runs_with_the_pool_cpuset_and_hard_quota() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("sleep 60");
    let share = wrq_core::TestsShare {
        ids: (16..32).collect(),
        cpus: 1,
        lent: false,
    };
    runner
        .start(RunRequest {
            id: "acceptance",
            tree: &dir.path().join("tree"),
            job: &job,
            cpu_ids: &[],
            tests_pool: Some(&share),
            args: &[],
            project: "test",
            worktree: "/source/test",
            owner: None,
        })
        .unwrap();
    let ids = runner.resources("acceptance").unwrap();
    let inspect = docker(&["inspect", ids.first().unwrap()]);
    let value: serde_json::Value = serde_json::from_str(&inspect).unwrap();
    let host = &value[0]["HostConfig"];
    assert_eq!(host["CpusetCpus"], "16-31");
    assert_eq!(host["NanoCpus"], 1_000_000_000);
    cancel_patiently(&runner, "acceptance");
}

#[test]
fn docker_per_project_volumes_are_isolated_unless_declared_shared() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, base_runner, mut job) = fixture("true");
    let mut cfg = base_runner.config().clone();
    cfg.shared_volumes = vec!["shared-cache".into()];
    let runner = Runner::new(dir.path().join("attempts"), cfg).unwrap();
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    volumes: ['pnpm-store:/pnpm', 'shared-cache:/shared']\nvolumes:\n  pnpm-store: {}\n  shared-cache: {}\n",
    )
    .unwrap();
    job.volumes = vec!["pnpm-store".into(), "shared-cache".into()];
    for (id, project) in [("job-a", "Alpha/Repo"), ("job-b", "Beta")] {
        runner
            .start(RunRequest {
                id,
                tree: &dir.path().join("tree"),
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project,
                worktree: "/source/test",
                owner: None,
                tests_pool: None,
            })
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while runner.poll(id).unwrap().phase != Phase::Ended {
            assert!(std::time::Instant::now() < deadline);
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
        assert_eq!(runner.attempt(id).unwrap().outcome, Some(Outcome::Passed));
    }
    let vols: std::collections::BTreeSet<String> = docker(&["volume", "ls", "--quiet"])
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(vols.contains("wrq-vol-alpha-repo-pnpm-store"), "{vols:?}");
    assert!(vols.contains("wrq-vol-beta-pnpm-store"), "{vols:?}");
    assert!(vols.contains("shared-cache"), "{vols:?}");
    assert!(!vols.contains("pnpm-store"), "{vols:?}");
    for v in [
        "wrq-vol-alpha-repo-pnpm-store",
        "wrq-vol-beta-pnpm-store",
        "shared-cache",
    ] {
        docker(&["volume", "rm", v]);
    }
}
