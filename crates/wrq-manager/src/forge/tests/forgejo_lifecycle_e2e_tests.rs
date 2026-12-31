//! Real Forgejo and the shipped one-job, on a private Docker network.
use super::{daemon_socket, docker, wait_for, Service};
use base64::Engine;
use serde_json::{json, Value};
use std::{
    cell::RefCell, collections::BTreeSet, fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc,
    time::Duration,
};
use wrq_runner::{Outcome, Phase};

const SERVER: &str = "codeberg.org/forgejo/forgejo:16.0.7@sha256:c0fddfc04075e4198cc8e075fe6a1182984a5a7d5951c3a3c39b7fba2f10fbce";
const REPO: &str = "/repos/owner/repo";
const WORKFLOW: &str = "on: [workflow_dispatch]\njobs:\n  hold:\n    runs-on: lifecycle\n    steps:\n      - run: echo wrq-fixture-workflow-output; touch /started; sleep 180\n";

struct Forge {
    name: String,
    root: tempfile::TempDir,
    url: String,
    token: String,
    task_volumes: RefCell<BTreeSet<String>>,
}

impl Drop for Forge {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup_attempts() {
            eprintln!("Forgejo fixture attempt cleanup: {error:#}");
        }
        crate::docker_fixture_tests::remove_all(self.root.path(), &self.name);
        // This disposable engine's fixture tracks its exact random names while its task is mounted.
        for name in self.task_volumes.get_mut().iter() {
            let _removed = std::process::Command::new("timeout")
                .args(["15", "docker", "volume", "rm", name])
                .output();
        }
        // Both IDs are private to this test; never remove an object by name alone.
        for (kind, format) in [
            ("container", "{{index .Config.Labels \"wrq.test.id\"}}"),
            ("network", "{{index .Labels \"wrq.test.id\"}}"),
            ("volume", "{{index .Labels \"wrq.test.id\"}}"),
        ] {
            let run = |args: &[&str]| {
                std::process::Command::new("timeout")
                    .args(["15", "docker"])
                    .args(args)
                    .output()
            };
            let name = if kind == "volume" {
                "wrq-tools"
            } else {
                &self.name
            };
            if run(&[kind, "inspect", "--format", format, name]).is_ok_and(|out| {
                out.status.success() && out.stdout.trim_ascii() == self.name.as_bytes()
            }) {
                let args = if kind == "container" {
                    vec![kind, "rm", "-fv", name]
                } else {
                    vec![kind, "rm", name]
                };
                let _removed = run(&args);
            }
        }
    }
}

impl Forge {
    fn cleanup_attempts(&self) -> anyhow::Result<()> {
        // The service has stopped. Use runner cleanup while task mounts are still inspectable.
        if crate::docker_fixture_tests::runner_id(self.root.path()).is_none() {
            return Ok(());
        }
        let runner = self.runner()?;
        for entry in fs::read_dir(self.root.path().join("attempts"))? {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(id) = name
                .to_str()
                .filter(|id| id.starts_with("ci-") && runner.has_attempt(id).unwrap_or(false))
            {
                if let Some(main) = runner
                    .recover_attempt(id)?
                    .main_container_id
                    .filter(|main| runner.resources(id).is_ok_and(|owned| owned.contains(main)))
                {
                    // This full ID was recorded by our runner at create. A paused one-job
                    // must be resumed before production cleanup can stop it.
                    let _ignored = std::process::Command::new("timeout")
                        .args(["15", "docker", "unpause", &main])
                        .output();
                }
                let settled = runner.cancel(id)?;
                anyhow::ensure!(settled.cleaned, "fixture attempt {id} was not cleaned");
            }
        }
        Ok(())
    }

    fn start() -> Self {
        let root = tempfile::tempdir_in(fs::canonicalize("../../tmp").unwrap()).unwrap();
        let name = format!(
            "wrq-forge-{}",
            root.path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .trim_start_matches('.')
                .to_lowercase()
        );
        let mut forge = Self {
            name,
            root,
            url: String::new(),
            token: String::new(),
            task_volumes: RefCell::default(),
        };
        let label = format!("wrq.test.id={}", forge.name);
        docker(&["network", "create", "--label", &label, &forge.name]);
        // Docker create leaves an existing named volume and its labels unchanged.
        docker(&["volume", "create", "--label", &label, "wrq-tools"]);
        let internal = format!("http://{}:3000", forge.name);
        docker(&[
            "run",
            "-d",
            "--name",
            &forge.name,
            "--label",
            &label,
            "--network",
            &forge.name,
            "-p",
            "127.0.0.1::3000",
            "--tmpfs",
            "/data",
            "-e",
            "FORGEJO__database__DB_TYPE=sqlite3",
            "-e",
            "FORGEJO__security__INSTALL_LOCK=true",
            "-e",
            &format!("FORGEJO__server__ROOT_URL={internal}"),
            "-e",
            "FORGEJO__actions__ENABLED=true",
            SERVER,
        ]);
        let address = docker(&["port", &forge.name, "3000/tcp"]);
        forge.url = format!("http://{address}/api/v1");
        wait_for("disposable Forgejo to start", || {
            ureq::get(&format!("{}/version", forge.url))
                .timeout(Duration::from_secs(1))
                .call()
                .is_ok()
        });
        forge.cli(&[
            "admin",
            "user",
            "create",
            "--username",
            "owner",
            "--password",
            "test-only-fixture-password",
            "--email",
            "owner@example.invalid",
            "--admin",
            "--must-change-password=false",
        ]);
        forge.token = forge.new_token("fixture", "all");
        forge.secret("registration", &forge.registration('1'));
        forge.secret("token", &forge.new_token("wrq", "read:repository"));
        forge.api(
            "POST",
            "/user/repos",
            &json!({"name":"repo","auto_init":true,"default_branch":"main"}),
        );
        let workflow = WORKFLOW.replace("  hold:", &format!("  {}:", forge.name));
        let content = base64::engine::general_purpose::STANDARD.encode(workflow);
        forge.api(
            "POST",
            &format!("{REPO}/contents/.forgejo/workflows/check.yml"),
            &json!({"content":content,"message":"Add fixture workflow"}),
        );
        forge
    }

    fn cli(&self, args: &[&str]) -> String {
        let mut cmd = vec![
            "exec",
            "--user",
            "git",
            &self.name,
            "forgejo",
            "--config",
            "/data/gitea/conf/app.ini",
        ];
        cmd.extend(args);
        docker(&cmd)
    }

    fn registration(&self, digit: char) -> String {
        let secret = digit.to_string().repeat(40);
        let uuid = self.cli(&[
            "forgejo-cli",
            "actions",
            "register",
            "--secret",
            &secret,
            "--labels",
            "lifecycle",
        ]);
        let address = format!("http://{}:3000", self.name);
        json!({"uuid":uuid,"token":secret,"address":address}).to_string()
    }

    fn new_token(&self, name: &str, scopes: &str) -> String {
        self.cli(&[
            "admin",
            "user",
            "generate-access-token",
            "--username",
            "owner",
            "--token-name",
            name,
            "--scopes",
            scopes,
            "--raw",
        ])
    }

    fn secret(&self, name: &str, value: &str) {
        let path = self.root.path().join(name);
        fs::write(&path, value).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn api(&self, method: &str, path: &str, body: &Value) -> Value {
        let request = ureq::request(method, &format!("{}{path}", self.url))
            .timeout(Duration::from_secs(5))
            .set("Authorization", &format!("token {}", self.token))
            .set("Content-Type", "application/json");
        let response = if body.is_null() {
            request.call()
        } else {
            request.send_string(&body.to_string())
        }
        .unwrap_or_else(|error| panic!("{method} {path}: {error}"));
        if response.status() == 204 {
            Value::Null
        } else {
            serde_json::from_reader(response.into_reader()).unwrap()
        }
    }

    fn task_status(&self) -> Value {
        self.api("GET", &format!("{REPO}/actions/tasks"), &Value::Null)["workflow_runs"][0]
            ["status"]
            .clone()
    }

    fn config(&self) -> wrq_core::HostConfig {
        let root = self.root.path();
        let mut config = super::host(
            &self.url,
            root.join("token").to_str().unwrap(),
            root.join("cfg").to_str().unwrap(),
        );
        config.image_job_min_age_secs = u64::MAX;
        config.image_prepared_min_age_secs = u64::MAX;
        let ci = config.forgejo_mut("forgejo").unwrap();
        ci.job_label = Some("lifecycle".into());
        ci.image = "code.forgejo.org/forgejo/runner:13.2.0".into();
        ci.job_image = "mirror.gcr.io/library/alpine:3.20".into();
        ci.network = Some(self.name.clone());
        ci.docker_socket = daemon_socket();
        ci.registration_file = root.join("registration").to_str().unwrap().into();
        config
    }

    fn runner(&self) -> Result<wrq_runner::Runner, wrq_runner::Error> {
        wrq_runner::Runner::open(self.root.path().join("attempts"), self.runner_config())
    }

    fn attempt(&self, id: &str) -> wrq_runner::Attempt {
        self.runner().unwrap().recover_attempt(id).unwrap()
    }

    fn runner_config(&self) -> wrq_runner::RunnerConfig {
        wrq_runner::RunnerConfig {
            host: self.name.clone(),
            stop_grace: Duration::from_secs(1),
            ..Default::default()
        }
    }

    fn service(&self) -> Service {
        Service::start(
            self.root.path(),
            self.config(),
            self.runner_config(),
            &Arc::default(),
        )
    }

    fn dispatch(&self) {
        self.api(
            "POST",
            &format!("{REPO}/actions/workflows/check.yml/dispatches"),
            &json!({"ref":"main"}),
        );
    }

    fn start_job(&self, service: &Service) -> (String, String) {
        self.dispatch();
        self.wait_for_task(service)
    }

    fn wait_for_task(&self, service: &Service) -> (String, String) {
        let mut found = None;
        wait_for("the real workflow step to start", || {
            let task = docker(&[
                "ps",
                "-q",
                "--filter",
                "label=wrq.component=ci-task",
                "--filter",
                &format!("label=wrq.host={}", self.name),
            ]);
            if task.is_empty() {
                if let Some(job) = service
                    .jobs()
                    .into_iter()
                    .find(|job| job.phase == Phase::Ended)
                {
                    let mut request = crate::Request::new("wait");
                    request.id = Some(job.id.clone());
                    panic!(
                        "{} ended before its workflow step started: {:?}; {:?}",
                        job.id,
                        job.outcome,
                        service.call(&request).logs
                    );
                }
                return false;
            }
            if !std::process::Command::new("timeout")
                .args(["5", "docker", "exec", &task, "test", "-f", "/started"])
                .status()
                .unwrap()
                .success()
            {
                return false;
            }
            found = Some((
                service
                    .jobs()
                    .into_iter()
                    .find(|job| job.phase == Phase::Running)
                    .unwrap()
                    .id,
                task,
            ));
            true
        });
        assert_eq!(self.task_status(), "running");
        let (id, task) = found.unwrap();
        self.task_volumes
            .borrow_mut()
            .extend(task_volume_names(&task));
        (id, task)
    }

    fn assert_workflow_log_stays_on_forge(&self, run: u64, id: &str) {
        let jobs = self.api(
            "GET",
            &format!("{REPO}/actions/runs/{run}/jobs"),
            &Value::Null,
        );
        let job = jobs[0]["id"].as_u64().unwrap();
        let marker = "wrq-fixture-workflow-output";
        wait_for("Forgejo to receive the workflow marker", || {
            ureq::get(&format!("{}{REPO}/actions/jobs/{job}/logs", self.url))
                .timeout(Duration::from_secs(2))
                .set("Authorization", &format!("token {}", self.token))
                .call()
                .is_ok_and(|response| response.into_string().is_ok_and(|log| log.contains(marker)))
        });
        let one_job = self.attempt(id).main_container_id.unwrap();
        let logs = std::process::Command::new("timeout")
            .args(["5", "docker", "logs", &one_job])
            .output()
            .unwrap();
        assert!(logs.status.success());
        for (stream, bytes) in [("stdout", logs.stdout), ("stderr", logs.stderr)] {
            assert!(
                !String::from_utf8_lossy(&bytes).contains(marker),
                "workflow output leaked to one-job {stream}"
            );
        }
    }

    fn cancel_run(&self) {
        let runs = self.api("GET", &format!("{REPO}/actions/runs"), &Value::Null);
        let run = runs["workflow_runs"][0]["id"].as_u64().unwrap();
        self.api(
            "POST",
            &format!("{REPO}/actions/runs/{run}/cancel"),
            &Value::Null,
        );
    }
}

fn assert_end(service: &Service, id: &str, outcome: Outcome) -> crate::Job {
    wait_for("wrq to settle the workflow", || {
        service.phase(id) == Some(Phase::Ended)
    });
    let job = service.jobs().into_iter().find(|job| job.id == id).unwrap();
    assert_eq!(job.outcome, Some(outcome));
    job
}

// Cold Forgejo startup and dispatch can exceed 5 s; bound the metadata probe to 10 s.
#[test]
fn real_forgejo_records_run_triggers() {
    use crate::forge_adapter::{ForgeAdapter, Forgejo};
    let forge = Forge::start();
    forge.dispatch();
    let config = forge.config();
    let settings = config.only_forgejo().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let (repo, job) = loop {
        if let Some(job) = Forgejo::poll(settings).unwrap().0.into_iter().next() {
            break job;
        }
        assert!(std::time::Instant::now() < deadline, "no waiting dispatch");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
    };
    let provisioned = Forgejo::provision(settings, &repo, &job).unwrap().unwrap();
    let source = crate::forgejo_ci::resolve(settings, provisioned.metadata);
    assert_eq!(source.actor.as_deref(), Some("owner"), "{source:?}");
    assert_eq!(source.event.as_deref(), Some("workflow_dispatch"));
}

// Real Forgejo and two coordinator roots: allow up to 30 s for both starts and cleanup.
// r[verify ci.forge-claim]
#[test]
fn real_forgejo_refuses_a_second_site_claim_of_the_exact_handle() {
    let forge = Forge::start();
    forge.dispatch();
    let (mut handle, mut run) = (String::new(), 0);
    let config = forge.config();
    let poll = || crate::forgejo_ci::poll_all(config.only_forgejo().unwrap()).unwrap();
    wait_for("the handle to be listed", || {
        let (jobs, complete) = poll();
        assert!(complete);
        jobs.first().is_some_and(|(_, job)| {
            handle.clone_from(&job.handle);
            run = job.run_id;
            true
        })
    });
    let winner = forge.service();
    let (id, _) = forge.wait_for_task(&winner);
    assert_eq!(id, crate::forgejo_job::ci_job_id(&handle));
    forge.assert_workflow_log_stays_on_forge(run, &id);
    assert!(
        poll().0.is_empty(),
        "Forgejo still lists the claimed handle"
    );

    // Give the second site the waiting snapshot from before the claim. Its one-job
    // still talks to the real forge, using a separate coordinator and runner root.
    let stale = super::FakeForgejo::start(&[&handle]);
    let loser = Forge {
        name: format!("{}-loser", forge.name),
        root: tempfile::tempdir_in(forge.root.path()).unwrap(),
        url: stale.url.clone(),
        token: String::new(),
        task_volumes: RefCell::default(),
    };
    loser.secret("registration", &forge.registration('2'));
    let mut config = forge.config();
    let ci = config.forgejo_mut("forgejo").unwrap();
    ci.registration_file = loser
        .root
        .path()
        .join("registration")
        .to_str()
        .unwrap()
        .into();
    ci.api_url.clone_from(&loser.url);
    ci.token_file = super::token_file(loser.root.path());
    ci.config_dir = loser.root.path().join("cfg").to_str().unwrap().into();
    ci.job_label = None;
    let site = Service::start(
        loser.root.path(),
        config,
        loser.runner_config(),
        &Arc::default(),
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    wait_for("the second site to settle", || {
        assert!(
            std::time::Instant::now() < deadline,
            "second site: {:?}",
            site.phase(&id)
        );
        site.phase(&id) == Some(Phase::Ended)
    });
    let attempt = loser.attempt(&id);
    let ended = site.jobs().into_iter().find(|job| job.id == id).unwrap();
    assert_eq!(
        ended.outcome,
        Some(Outcome::Cancelled),
        "{:?}",
        attempt.log_lines()
    );
    assert!(attempt.cleaned);
    assert!(attempt.forgejo_task().is_none());
    assert!(ended
        .attempt
        .unwrap()
        .diagnostics
        .iter()
        .any(|note| note.contains("claim refused")));
    assert!(!attempt
        .log_lines()
        .iter()
        .any(|line| line.text.contains("may remain claimed")));
    assert_eq!(
        stale
            .task_requests
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(forge.task_status(), "running");
    assert_eq!(winner.phase(&id), Some(Phase::Running));
}

fn task_volume_names(task: &str) -> impl Iterator<Item = String> {
    let mounts: Vec<Value> =
        serde_json::from_str(&docker(&["inspect", "--format", "{{json .Mounts}}", task])).unwrap();
    mounts.into_iter().filter_map(|mount| {
        let name = mount["Name"].as_str()?;
        (mount["Type"] == "volume" && name != "wrq-tools").then(|| name.to_owned())
    })
}

// About 8 s: real server and task startup, then teardown with a paused one-job.
#[test]
fn real_forgejo_cleanup_retains_unproved_task_volume_pair() {
    let forge = Forge::start();
    let service = forge.service();
    let (id, task) = forge.start_job(&service);
    let pair = forge.task_volumes.borrow().clone();
    assert_eq!(pair.len(), 2);
    assert!(pair.iter().any(|name| name
        .strip_suffix("-env")
        .is_some_and(|base| pair.contains(base))));
    docker(&["pause", &forge.attempt(&id).main_container_id.unwrap()]);
    service.stop();
    forge.cleanup_attempts().unwrap();
    assert!(docker(&["ps", "-aq", "--filter", &format!("id={task}")]).is_empty());
    for name in pair {
        let filter = format!("name=^{name}$");
        assert_eq!(docker(&["volume", "ls", "-q", "--filter", &filter]), name);
    }
}

fn event_time() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    format!("{}.{:09}", now.as_secs(), now.subsec_nanos())
}

// These cases need about 8 s each on a warm engine: server setup, one-job start and cleanup.
#[test]
fn real_forgejo_cancels_running_job() {
    let forge = Forge::start();
    let service = forge.service();
    let (id, task) = forge.start_job(&service);
    forge.cancel_run();
    assert_end(&service, &id, Outcome::Cancelled);
    assert_eq!(forge.task_status(), "cancelled");
    assert_eq!(
        docker(&[
            "ps",
            "-aq",
            "--filter",
            &format!("label=wrq.host={}", forge.name),
            "--filter",
            &format!("label=wrq.job={id}")
        ]),
        ""
    );
    assert_eq!(
        docker(&["ps", "-aq", "--filter", &format!("id={task}")]),
        ""
    );
    service.stop();
}

// About 8 s: real server and workflow startup, then Docker sends SIGTERM to one-job.
#[test]
fn real_forgejo_container_stop_reports_final_task_state() {
    let forge = Forge::start();
    let service = forge.service();
    let (id, _) = forge.start_job(&service);
    let one_job = forge.attempt(&id).main_container_id.unwrap();
    docker(&["stop", "--time", "15", &one_job]);
    let status = forge.task_status();
    assert!(
        matches!(status.as_str(), Some("cancelled" | "failure")),
        "Forgejo did not receive the final task state during Docker's stop grace: {status}"
    );
    let outcome = if status == "cancelled" {
        Outcome::Cancelled
    } else {
        Outcome::Failed(1)
    };
    assert_end(&service, &id, outcome);
}

#[test]
fn real_forgejo_runner_restart() {
    let forge = Forge::start();
    let service = forge.service();
    let since = event_time();
    let (id, _) = forge.start_job(&service);
    let before = service.jobs().into_iter().find(|job| job.id == id).unwrap();
    let original = forge.attempt(&id).main_container_id.unwrap();
    service.stop();
    let service = forge.service();
    // The mounted socket can be reopened, but an attached Docker exec stream cannot.
    let ended = assert_end(&service, &id, Outcome::Failed(1));
    assert_eq!(ended.attempt_number, before.attempt_number);
    assert_eq!(
        forge.attempt(&id).main_container_id.as_ref(),
        Some(&original)
    );
    assert_eq!(
        docker(&[
            "events",
            "--since",
            &since,
            "--until",
            &event_time(),
            "--filter",
            "type=container",
            "--filter",
            "event=create",
            "--filter",
            &format!("label=wrq.host={}", forge.name),
            "--filter",
            "label=com.docker.compose.service=job",
            "--format",
            "{{.Actor.ID}}",
        ]),
        original,
        "exactly the original one-job must have been created"
    );
    assert_eq!(forge.task_status(), "failure");
    service.stop();
}

// Stop reaching the runner, but leave the real one-job alive during the contact grace.
// r[verify ci.host-loss]
#[test]
fn real_forgejo_host_loss_does_not_settle_the_forge() {
    let forge = Forge::start();
    let service = forge.service();
    let (id, _) = forge.start_job(&service);
    let one_job = forge.attempt(&id).main_container_id.unwrap();
    // Freeze the reporter to model the host losing reach to Forgejo while the coordinator
    // clocks the lack of runner replies. The real Forgejo task must remain claimed.
    docker(&["pause", &one_job]);
    service.stop();
    let root: &Path = forge.root.path();
    let mut coordinator = crate::Manager::open(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        forge.config(),
        120_000,
    )
    .unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    let mut host = pool.hosts.remove("0").unwrap();
    let policy = host.ledger.config().contact;
    host.name.clone_from(&forge.name);
    pool.hosts.insert(forge.name.clone(), host);
    coordinator.state.pool = Some(pool);
    coordinator.state.jobs.get_mut(&id).unwrap().host = Some(forge.name.clone());
    coordinator.host_answered(&forge.name, 0);
    coordinator
        .contact_tick(policy.silent_after.as_secs() * 1000)
        .unwrap();
    assert_eq!(coordinator.state.jobs[&id].phase, Phase::Running);
    coordinator
        .contact_tick((policy.silent_after + policy.lost_grace).as_secs() * 1000)
        .unwrap();
    assert!(coordinator.ended_host_lost(&id));
    assert!(
        matches!(&coordinator.state.jobs[&id].outcome, Some(Outcome::Error(reason))
        if reason.contains("host lost") && reason.contains("check the workflow in Forgejo"))
    );
    assert_eq!(forge.task_status(), "running");
    forge.cancel_run();
    assert_eq!(forge.task_status(), "cancelled");
    docker(&["unpause", &one_job]);
    let runner = wrq_runner::Runner::new(root.join("attempts"), forge.runner_config()).unwrap();
    let mut late = None;
    wait_for("the late attempt to finish cleanup", || {
        let attempt = runner.poll(&id).unwrap();
        late = (attempt.phase == Phase::Ended && attempt.cleaned).then_some(attempt);
        late.is_some()
    });
    let outcome = coordinator.state.jobs[&id].outcome.clone();
    crate::pool_service::settle_task(
        &mut coordinator,
        &id,
        Ok(crate::runner_transport::RunnerReply {
            host: Some(forge.name.clone()),
            attempt: late,
            ..Default::default()
        }),
        ((policy.silent_after + policy.lost_grace).as_secs() + 1) * 1000,
    )
    .unwrap();
    assert!(coordinator.ended_host_lost(&id));
    assert_eq!(coordinator.state.jobs[&id].phase, Phase::Ended);
    assert_eq!(coordinator.state.jobs[&id].outcome, outcome);
    assert_eq!(forge.task_status(), "cancelled");
}
