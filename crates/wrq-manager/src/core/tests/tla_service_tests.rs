use crate::{Manager, Request, Response, SqliteStore, Store};
use std::{
    fs,
    io::{Cursor, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use wrq_core::{HostConfig, JobFile};
use wrq_runner::{Outcome, Phase, RunRequest, Runner, RunnerConfig};

#[path = "tla_service_e2e_tests.rs"]
mod e2e;

pub(crate) fn config() -> HostConfig {
    HostConfig::parse(&format!("[cpus]\ntla=[0]\ngeneral=[]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1GiB'\nmin_free_percent=0\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='30s'\n[tla]\ntlx_rev='{}'", include_str!("../../../../../just/deps/tlx.rev").trim())).unwrap()
}

pub(crate) fn open(root: &Path) -> Manager<SqliteStore> {
    Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        config(),
        120_000,
    )
    .unwrap()
}

pub(crate) fn submission() -> crate::Submission {
    model_submission(
        "Tiny",
        include_bytes!("../../../../wrq-runner/tests/fixtures/tla/Tiny.tla"),
        b"INIT Init\nNEXT Next\nINVARIANT Safe\n",
    )
}

fn quint_submission(host: &HostConfig, settings: &str) -> crate::Submission {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let text = format!("[jobs.model]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\nconstraint='now <= 6'\n{settings}");
    let file = JobFile::parse(&text).unwrap();
    let declaration = file.quint("model").unwrap().unwrap();
    let contents = wrq_core::TlaContents::new(
        vec![wrq_core::TlaFile {
            path: "model/holder.qnt".into(),
            bytes: include_bytes!("../../../../wrq-runner/tests/fixtures/quint/holder.qnt")
                .to_vec(),
        }],
        wrq_core::TlaLimits::default(),
    )
    .unwrap();
    let identity = host.tla.quint_identity(declaration.engine).unwrap();
    let mut archive = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    archive.write_all(&contents.tarball().unwrap()).unwrap();
    let mut input = submission();
    input.job_file = text;
    input.id = wrq_core::tla_id(&wrq_core::tla_manifest(
        &declaration.module,
        &contents,
        &declaration.identity_options("holder.qnt"),
        &identity,
    ));
    input.archive = STANDARD.encode(archive.finish().unwrap());
    input.tla.as_mut().unwrap().configuration = "holder.qnt".into();
    input.tla.as_mut().unwrap().identity = identity;
    input
}

// r[verify jobs.model-compose]
#[test]
fn overlapping_quint_starts_use_their_own_compose_files() {
    let docker = wrq_runner::MockEngine::install();
    let engines =
        docker.quint_image(crate::tla_series_docker_tests::supervisor::binary().as_deref());
    interleave_compose_creates(&docker);
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut host = HostConfig::parse(&format!("[cpus]\ntla=[0,1,2]\ngeneral=[]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='30s'\n[tla]\ntlx_rev='{}'", include_str!("../../../../../just/deps/tlx.rev").trim())).unwrap();
    host.tla.jar_version = Some(wrq_core::jar_version(&engines.join("jars")).unwrap());
    let mut coordinator = Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.clone(),
        host.clone(),
        120_000,
    )
    .unwrap();
    let inputs = [
        ("invariants=['Safe']", wrq_core::Engine::Tlx, "Safe"),
        (
            "engine='tlc'\ninvariants=['ReleasedNeverActs']",
            wrq_core::Engine::Tlc,
            "ReleasedNeverActs",
        ),
        (
            "invariants=['NeverAtTheEnd']\nmust_fail='NeverAtTheEnd'",
            wrq_core::Engine::Tlx,
            "NeverAtTheEnd",
        ),
    ]
    .map(|(settings, engine, invariant)| (quint_submission(&host, settings), engine, invariant));
    for (input, _, _) in &inputs {
        coordinator.submit(input, 1).unwrap();
    }
    let tree = coordinator.state.jobs[&inputs[0].0.id].tree.clone();
    assert!(inputs
        .iter()
        .all(|(input, _, _)| coordinator.state.jobs[&input.id].tree == tree));
    let tree_compose = tree.join("compose.yml");
    let original = "services:\n  job:\n    image: alpine:3.20\n";
    fs::write(&tree_compose, original).unwrap();

    let config = RunnerConfig {
        disk_floor: 0,
        ..RunnerConfig::default()
    };
    let attempts = root.join("attempts");
    let runner = Arc::new(Runner::new(attempts.clone(), config.clone()).unwrap());
    let mut tasks = std::collections::BTreeMap::new();
    crate::service::tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut None,
        true,
        Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(tasks.len(), inputs.len());
    let started: Vec<_> = tasks
        .into_values()
        .map(|task| crate::service::join(task).unwrap())
        .collect();
    drop(runner);
    let runner = Runner::new(attempts, config).unwrap();
    for (input, engine, invariant) in &inputs {
        let initial = started
            .iter()
            .find(|attempt| attempt.id == input.id)
            .unwrap();
        assert_eq!(initial.phase, Phase::Running, "{:?}", initial.outcome);
        let saved = runner.recover_attempt(&input.id).unwrap();
        let base = runner.directory(&input.id).join("compose.yml");
        assert_eq!(saved.tree.join(&saved.compose), base);
        assert!(fs::read_to_string(&base)
            .unwrap()
            .contains("ghcr.io/martynovs/wrq-model-check:"));
        assert_compose_calls(&docker.cgroup_root(), &saved.project_name, &tree, &base);
        let exec: wrq_runner::ExecRequest = serde_json::from_slice(
            &fs::read(runner.directory(&input.id).join("exec.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(exec.engine, *engine);
        assert_eq!(exec.quint.unwrap().invariants, [*invariant]);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let attempt = runner.poll(&input.id).unwrap();
            if let Some(outcome) = attempt.outcome {
                assert_eq!(outcome, Outcome::Passed, "{}", input.id);
                break;
            }
            assert!(Instant::now() < deadline, "{} did not finish", input.id);
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
    }
    assert_eq!(fs::read_to_string(tree_compose).unwrap(), original);
}

fn assert_compose_calls(traces: &Path, project: &str, tree: &Path, base: &Path) {
    let override_path = base.with_file_name("override.yml");
    let prefix = format!(
        "compose --project-name {project} --project-directory {} --file {} --file {}",
        tree.display(),
        base.display(),
        override_path.display()
    );
    for (action, suffix) in [
        ("config", "--format json job"),
        ("create", "--build job"),
        ("start", "job"),
    ] {
        let trace = traces.join(format!("{project}.{action}"));
        let call = fs::read_to_string(trace).unwrap();
        assert_eq!(
            call,
            format!("{prefix} {action} {suffix}\n"),
            "Compose {action} for {project}"
        );
    }
}

// Record Compose calls separately by project and action so concurrent appends cannot mix them.
// All three starts must reach Compose create before any of them reads its base file again.
fn interleave_compose_creates(docker: &wrq_runner::MockEngine) {
    let dir = docker.cgroup_root();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    docker.on_call(move |_, op| {
        if let Some(rest) = op.strip_prefix("compose ") {
            let words: Vec<&str> = rest.split_whitespace().collect();
            let project = words
                .windows(2)
                .find_map(|w| (w[0] == "--project-name").then_some(w[1]))
                .unwrap_or_default();
            for action in ["config", "create", "start"] {
                if words.contains(&action) {
                    use std::io::Write as _;
                    let mut file = fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(dir.join(format!("{project}.{action}")))
                        .unwrap();
                    writeln!(file, "{op}").unwrap();
                    if action == "create" {
                        barrier.wait();
                    }
                    break;
                }
            }
        }
        None
    });
}

pub(crate) fn model_submission(spec: &str, module: &[u8], cfg: &[u8]) -> crate::Submission {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut submission = crate::manager_tests::tla_submission();
    let identity = format!(
        "tlx {}",
        include_str!("../../../../../just/deps/tlx.rev").trim()
    );
    let contents = wrq_core::TlaContents::new(
        vec![
            wrq_core::TlaFile {
                path: format!("model/{spec}.tla"),
                bytes: module.to_vec(),
            },
            wrq_core::TlaFile {
                path: "model/job.cfg".into(),
                bytes: cfg.to_vec(),
            },
        ],
        wrq_core::TlaLimits::default(),
    )
    .unwrap();
    submission.job_file = format!("[jobs.model]\nkind='tla'\nspec='{spec}'\ncfgs=['Spec.cfg']");
    submission.id = wrq_core::tla_id(&wrq_core::tla_manifest(spec, &contents, &[], &identity));
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&contents.tarball().unwrap()).unwrap();
    submission.archive = STANDARD.encode(encoder.finish().unwrap());
    submission.tla.as_mut().unwrap().identity = identity;
    submission
}

struct Service {
    root: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<anyhow::Result<()>>>,
}

impl Service {
    fn start(root: &Path, runner: RunnerConfig) -> Self {
        Self::start_config(root, runner, config())
    }
    fn start_config(root: &Path, runner: RunnerConfig, host: HostConfig) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let directory = root.to_path_buf();
        let thread = std::thread::spawn(move || {
            crate::service::serve_inner(
                &directory,
                host,
                runner,
                120_000,
                crate::ArchiveLimits::default(),
                Duration::from_secs(180),
                &stopped,
                None,
                None,
            )
            .map(|_switch| ())
        });
        crate::service_tests::wait_recovered(root);
        Self {
            root: root.into(),
            stop,
            thread: Some(thread),
        }
    }
    fn call(&self, request: &Request) -> Response {
        let mut response = Vec::new();
        crate::proxy(
            &self.root,
            &request.verb,
            Cursor::new(format!("{}\n", serde_json::to_string(request).unwrap())),
            &mut response,
        )
        .unwrap();
        let response: Response = serde_json::from_slice(&response).unwrap();
        assert!(response.error.is_none(), "{:?}", response.error);
        response
    }
    fn ended(&self, request: &Request) -> crate::Job {
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            let job = self.call(request).jobs.into_iter().next().unwrap();
            if matches!(job.phase, Phase::Ended | Phase::Paused) {
                return job;
            }
            assert!(Instant::now() < deadline, "TLA resubmission did not end");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let result = self.thread.take().unwrap().join().unwrap();
        assert!(result.is_ok(), "{result:?}");
    }
}

#[test]
fn cancelled_model_releases_ledger_after_runner_settles() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let mut coordinator = open(&root);
    let mut request = Request::new("submit");
    request.submission = Some(submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 1).unwrap();
    let admission = coordinator.state.ledger.admit_next().unwrap();
    let job = coordinator.state.jobs[&id].clone();
    let file = JobFile::parse(&job.job_file).unwrap();
    let mut expansion = wrq_runner::expand_tla(
        &job.name,
        file.tla(&job.name).unwrap().unwrap(),
        job.tla.as_ref().unwrap(),
        &admission,
        config().size(wrq_core::Size::Small),
    )
    .unwrap();
    expansion.job.command = vec!["sh".into(), "-c".into(), "sleep 300".into()];
    expansion.compose = "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n".into();
    let runner = Runner::new(
        root.join("attempts"),
        RunnerConfig {
            host: "cancel-ledger".into(),
            stop_grace: Duration::ZERO,
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let running = runner
        .start_tla(
            RunRequest {
                id: &id,
                tree: &job.tree,
                job: &expansion.job,
                cpu_ids: &admission.cpus,
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &expansion.compose,
            &expansion.exec,
            job.expectation.as_ref().unwrap(),
        )
        .unwrap();
    coordinator.observed(&id, Ok(running), false).unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 1);
    let ended = runner.cancel(&id).unwrap();
    assert_eq!(ended.outcome, Some(Outcome::Cancelled));
    coordinator.observed(&id, Ok(ended), false).unwrap();
    assert_eq!(coordinator.state.ledger.running(), []);
}

// r[verify jobs.model-cache]
#[test]
fn docker_tla_resubmission_after_restart_with_retained_error() {
    resubmission_after_restart(false, None);
}

#[test]
fn docker_tla_resubmission_after_restart_with_expired_error() {
    resubmission_after_restart(true, None);
}

#[test]
fn docker_tla_resubmission_after_restart_with_retained_timeout() {
    resubmission_after_restart(false, Some(Outcome::Timeout));
}

#[test]
fn docker_tla_resubmission_after_restart_with_expired_cancellation() {
    resubmission_after_restart(true, Some(Outcome::Cancelled));
}

#[expect(
    clippy::too_many_lines,
    reason = "one fixture follows fresh attempts through restart and retention"
)]
fn resubmission_after_restart(expired: bool, previous: Option<Outcome>) {
    let docker = wrq_runner::MockEngine::install();
    let _ = docker.tla_image(crate::tla_series_docker_tests::supervisor::binary().as_deref());
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let runner_config = RunnerConfig {
        host: format!("retry-{}", root.file_name().unwrap().to_string_lossy()),
        disk_floor: 0,
        retention_age: if expired {
            Duration::ZERO
        } else {
            Duration::from_secs(3600)
        },
        ..RunnerConfig::default()
    };
    let mut coordinator = open(&root);
    let mut request = Request::new("submit");
    request.submission = Some(submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 1).unwrap();
    let admission = coordinator.state.ledger.admit_next().unwrap();
    let job = coordinator.state.jobs[&id].clone();
    let file = JobFile::parse(&job.job_file).unwrap();
    let expansion = wrq_runner::expand_tla(
        &job.name,
        file.tla(&job.name).unwrap().unwrap(),
        job.tla.as_ref().unwrap(),
        &admission,
        config().size(wrq_core::Size::Small),
    )
    .unwrap();
    let compose = "services:\n  job:\n    image: missing.invalid/wrq-intentionally-missing:never\n    pull_policy: never\n    working_dir: /job\n";
    let runner = Runner::new(root.join("attempts"), runner_config.clone()).unwrap();
    let mut first = runner
        .start_tla(
            RunRequest {
                id: &id,
                tree: &job.tree,
                job: &expansion.job,
                cpu_ids: &admission.cpus,
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            compose,
            &expansion.exec,
            job.expectation.as_ref().unwrap(),
        )
        .unwrap();
    assert!(matches!(first.outcome, Some(Outcome::Error(_))));
    if let Some(previous) = previous {
        // Restore old timeout/cancelled records too: their next submission must execute a
        // fresh attempt rather than observe the retained terminal result after restart.
        first.outcome = Some(previous);
        wrq_runner::save_attempt_to_db(runner.directory(&id).parent().unwrap(), &first).unwrap();
    }
    coordinator.observed(&id, Ok(first.clone()), false).unwrap();
    runner.maintain().unwrap();
    coordinator.local_runner = Some(Arc::new(runner));
    coordinator.retain_archives().unwrap();
    assert_eq!(root.join("attempts/expired").join(&id).exists(), expired);
    drop(coordinator);
    // Commit the resubmission, then restart before admission or creation of its new attempt.
    let mut reopened = open(&root);
    let queued = reopened.handle(&request, 2).unwrap().jobs.remove(0);
    assert_eq!(queued.id, id);
    assert_eq!(queued.phase, Phase::Queued);
    assert_eq!(queued.attempt_number, 1);
    reopened.state.jobs.get_mut(&id).unwrap().size = None;
    reopened.store.save(&reopened.state).unwrap();
    drop(reopened);
    let service = Service::start(&root, runner_config.clone());
    let mut wait = Request::new("wait");
    wait.id = Some(id.clone());
    let ended = service.ended(&wait);
    assert_eq!(ended.outcome, Some(Outcome::Passed), "{:?}", ended.fault);
    assert_eq!(ended.attempt_number, 1);
    assert_ne!(ended.attempt.as_ref().unwrap().started_ms, first.started_ms);
    assert!(service
        .call(&wait)
        .logs
        .iter()
        .any(|line| line.text.contains("Model checking completed")));
    drop(service);
    // Crash after runner settlement but before the coordinator commits its observation.
    let mut interrupted = open(&root);
    interrupted
        .state
        .ledger
        .submit(wrq_core::JobRequest {
            id: wrq_core::JobId::new(&id),
            kind: wrq_core::JobKind::Tla,
            priority: None,
            cpus: None,
            memory_mib: None,
            size: Some(wrq_core::Size::Small),
        })
        .unwrap();
    interrupted.state.ledger.admit_all();
    let job = interrupted.state.jobs.get_mut(&id).unwrap();
    job.phase = Phase::Running;
    job.outcome = None;
    interrupted.store.save(&interrupted.state).unwrap();
    drop(interrupted);
    let service = Service::start(&root, runner_config);
    assert_eq!(service.call(&wait).jobs[0].outcome, Some(Outcome::Passed));
}
