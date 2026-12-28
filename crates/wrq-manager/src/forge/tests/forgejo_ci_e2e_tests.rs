//! The `e2e` set of the Forgejo CI path: the kill of a one-job, whose task containers the
//! one-job starts through the daemon's socket, needs a real Docker, so only `just e2e` runs it,
//! against a local one. Everything it creates is labelled and removed.
use super::{containers, docker, wait_for, Service};
use crate::forgejo_ci_tests::{host, token_file, FakeForgejo};
use crate::forgejo_job::{ci_job_id, ci_job_request, CiProfile};
use crate::forgejo_registration_tests::runner_json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use wrq_runner::{Outcome, Phase};

#[path = "forgejo_lifecycle_e2e_tests.rs"]
mod e2e_lifecycle;

/// What the test created on the Docker host, removed when it ends, however it ends.
struct Created {
    root: PathBuf,
    host: String,
    image: String,
    _image_guard: crate::docker_fixture_tests::TestImage,
    stop: Arc<AtomicBool>,
}

impl Drop for Created {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        crate::docker_fixture_tests::remove_all(&self.root, &self.host);
    }
}

/// The base of the fake one-job: Alpine with the Docker client, so the fake can talk to the
/// daemon through the socket it is given.
fn docker_cli() -> &'static str {
    if std::env::var_os("WRQ_CI_RUN").is_some() {
        "mirror.gcr.io/library/docker:cli"
    } else {
        "docker:cli"
    }
}

/// An image that, like the shipped runner image, runs as user 1000. Its `forgejo-runner` prints its
/// arguments and fails unless it can read the config and the registration, talk to the daemon
/// through the Docker socket and see `DOCKER_HOST`; then it runs until `/release` exists.
fn build_fake_one_job_image(dir: &Path, tag: &str, test_id: &str) {
    fs::create_dir_all(dir).unwrap();
    let script = dir.join("forgejo-runner");
    fs::write(
        &script,
        "#!/bin/sh\necho \"one-job as $(id -u) $*\"\n\
         cat /data/config.yaml >/dev/null || { echo cannot read config; exit 1; }\n\
         cat /data/.runner >/dev/null 2>&1 || grep -q 'token:' /data/config.yaml \
         || { echo cannot read registration; exit 1; }\n\
         test \"$DOCKER_HOST\" = unix:///run/wrq-ci/docker.sock || { echo no DOCKER_HOST; exit 1; }\n\
         docker ps --quiet >/dev/null || { echo cannot use the docker socket; exit 1; }\n\
         until test -e /release; do sleep 0.05; done\n",
    )
    .unwrap();
    fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    fs::write(
        dir.join("Dockerfile"),
        format!(
            "FROM {}\nRUN mkdir /data && chown 1000:1000 /data\n\
             COPY forgejo-runner /usr/local/bin/forgejo-runner\nENTRYPOINT []\nUSER 1000:1000\n",
            docker_cli()
        ),
    )
    .unwrap();
    let run = std::env::var("WRQ_CI_RUN").unwrap_or_default();
    docker(&[
        "build",
        "--quiet",
        "--label",
        "wrq.test=forgejo-ci",
        "--label",
        &format!("wrq.test.id={test_id}"),
        "--label",
        "wrq.managed=true",
        "--label",
        "wrq.component=test",
        "--label",
        &format!("wrq.ci.run={run}"),
        "-t",
        tag,
        &dir.to_string_lossy(),
    ]);
}

/// The Docker socket as the daemon's host names it. The test runs beside the daemon with that
/// socket mounted at `/var/run/docker.sock`, and the daemon says where the file comes from; on a
/// plain local Docker the path is the same.
fn daemon_socket() -> String {
    let me = fs::read_to_string("/etc/hostname").unwrap_or_default();
    let inspected = Command::new("docker")
        .args([
            "inspect",
            "--format",
            "{{range .Mounts}}{{if eq .Destination \"/var/run/docker.sock\"}}{{.Source}}{{end}}{{end}}",
            me.trim(),
        ])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default();
    if inspected.is_empty() {
        "/var/run/docker.sock".into()
    } else {
        inspected
    }
}

/// The Docker client that adds no run label: `just e2e` puts a labelling shim first on `PATH` and
/// names the client under it in `WRQ_CI_DOCKER_REAL`.
fn real_docker() -> String {
    std::env::var("WRQ_CI_DOCKER_REAL").unwrap_or_else(|_| "docker".into())
}

fn raw_docker(args: &[&str]) -> String {
    let output = Command::new("timeout")
        .args(["600", &real_docker()])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

struct TaskResources {
    label: String,
    containers: Vec<String>,
    networks: Vec<String>,
    volumes: Vec<String>,
}
impl Drop for TaskResources {
    fn drop(&mut self) {
        let binary = real_docker();
        for (kind, names) in [
            ("container", &self.containers),
            ("network", &self.networks),
            ("volume", &self.volumes),
        ] {
            for name in names {
                let format = if kind == "container" {
                    "{{index .Config.Labels \"test.forgejo.run\"}}"
                } else {
                    "{{index .Labels \"test.forgejo.run\"}}"
                };
                let inspected = Command::new("timeout")
                    .args(["600", &binary, kind, "inspect", "--format", format, name])
                    .output();
                if !inspected.is_ok_and(|output| {
                    output.status.success()
                        && String::from_utf8_lossy(&output.stdout).trim() == self.label
                }) {
                    continue;
                }
                let _removed = Command::new("timeout")
                    .args(["600", &binary, kind, "rm", "--force", name])
                    .output();
            }
        }
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one Docker scenario verifies isolation and recovery"
)]
fn docker_forgejo_kill_cleans_only_attributable_task_resources() {
    let unique = format!("{}{}", std::process::id(), crate::service::now());
    let image = if std::env::var_os("WRQ_CI_RUN").is_some() {
        "mirror.gcr.io/library/alpine:3.20"
    } else {
        "alpine:3.20"
    };
    let run = std::env::var("WRQ_CI_RUN").unwrap_or_else(|_| unique.clone());
    let test_volume_label = format!("test.forgejo.run={unique}");
    let ci_label = format!("wrq.ci.run={run}");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let test_id = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let fake_image = format!("localhost/wrq-fake-kill:{unique}");
    let created = Created {
        root: root.clone(),
        host: format!("forgejo-kill-{unique}"),
        _image_guard: crate::docker_fixture_tests::TestImage::new(&fake_image, &test_id),
        image: fake_image,
        stop: Arc::clone(&stop),
    };
    build_fake_one_job_image(&dir.path().join("image"), &created.image, &test_id);
    // The task's own pair, a pair it shares with an unlabelled container, a lone volume, another
    // task's pair and an unlabelled container's volume.
    let names: Vec<String> = ["a", "a-env", "c", "c-env", "lone", "b", "b-env", "u"]
        .map(|s| format!("wrq-test-{unique}-{s}"))
        .into();
    let task = format!("FORGEJO-ACTIONS-TASK-{unique}_WORKFLOW-x_JOB-x");
    let other = format!("FORGEJO-ACTIONS-TASK-{unique}1_WORKFLOW-x_JOB-x");
    let outside = format!("wrq-test-outside-{unique}");
    // The step container of a `uses: docker://` step: no labels, same pair, the job's network.
    let docker_step = format!("FORGEJO-ACTIONS-TASK-{unique}_WORKFLOW-x_STEP-x");
    let owner = format!("wrq-test-owner-{unique}");
    let tenant = format!("wrq-test-tenant-{unique}");
    let other_network = format!("wrq-test-net-{unique}");
    let _resources = TaskResources {
        label: unique.clone(),
        containers: vec![
            task.clone(),
            docker_step.clone(),
            other.clone(),
            outside.clone(),
            owner.clone(),
            tenant.clone(),
        ],
        networks: vec![other_network.clone()],
        volumes: names.clone(),
    };
    // Another tenant's container with the owner's label, gone before the checks as a concurrent
    // gate's own is: the checks name only what this test created. It carries the run label and is
    // created after the guard, so `TaskResources` removes it should the test fail first.
    raw_docker(&[
        "run",
        "-d",
        "--name",
        &tenant,
        "--label",
        &test_volume_label,
        "--label",
        "wrq.acceptance=33",
        image,
        "sleep",
        "600",
    ]);
    let registration = dir.path().join("registration");
    fs::write(&registration, runner_json()).unwrap();
    fs::set_permissions(
        &registration,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    let fake = FakeForgejo::start(&["kill-handle"]);
    let mut config = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    let forgejo = config.forgejo_mut("forgejo").unwrap();
    forgejo.image.clone_from(&created.image);
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    forgejo.docker_socket = daemon_socket();
    let config_file = ci_job_request("kill-handle", "owner/repo", CiProfile::DEFAULT, forgejo)
        .unwrap()
        .config_file;
    let id = ci_job_id("kill-handle");
    let runner = wrq_runner::RunnerConfig {
        host: created.host.clone(),
        stop_grace: Duration::from_secs(1),
        ..Default::default()
    };
    let service = Service::start(&root, config, runner, &stop);
    wait_for("CI container", || {
        service.phase(&id) == Some(Phase::Running)
    });
    wait_for("one-job container", || {
        !containers(&created.host, &id).is_empty()
    });
    let one_job = containers(&created.host, &id)[0].clone();
    let instance = docker(&[
        "inspect",
        "--format",
        "{{index .Config.Labels \"wrq.runner\"}}",
        &one_job,
    ]);
    let config: serde_norway::Value =
        serde_norway::from_str(&fs::read_to_string(config_file).unwrap()).unwrap();
    let network = config["container"]["network"].as_str().unwrap();
    for name in &names {
        raw_docker(&[
            "volume",
            "create",
            "--label",
            "test.forgejo=kill",
            "--label",
            &test_volume_label,
            name,
        ]);
    }
    raw_docker(&[
        "network",
        "create",
        "--label",
        "test.forgejo=kill",
        "--label",
        &ci_label,
        "--label",
        &test_volume_label,
        &other_network,
    ]);
    raw_docker(&[
        "run",
        "-d",
        "--name",
        &other,
        "--label",
        "test.forgejo=kill",
        "--label",
        &ci_label,
        "--label",
        &test_volume_label,
        "--network",
        &other_network,
        "--cpus",
        "1",
        "--memory",
        "64m",
        "--label",
        "wrq.managed=true",
        "--label",
        "wrq.component=ci-task",
        "--label",
        &format!("wrq.job=another-{unique}"),
        "--label",
        &format!("wrq.runner={instance}"),
        "-v",
        &format!("{}:/b", names[5]),
        "-v",
        &format!("{}:/b-env", names[6]),
        image,
        "sleep",
        "600",
    ]);
    raw_docker(&[
        "run",
        "-d",
        "--name",
        &outside,
        "--label",
        "test.forgejo=kill",
        "--label",
        &test_volume_label,
        "-v",
        &format!("{}:/c", names[2]),
        "-v",
        &format!("{}:/u", names[7]),
        image,
        "sleep",
        "600",
    ]);
    raw_docker(&[
        "run",
        "-d",
        "--name",
        &owner,
        "--label",
        "test.forgejo=kill",
        "--label",
        &ci_label,
        "--label",
        &test_volume_label,
        "--label",
        "wrq.acceptance=33",
        "--cpus",
        "1",
        "--memory",
        "64m",
        image,
        "sleep",
        "600",
    ]);
    let mounts: Vec<String> = names
        .iter()
        .take(5)
        .enumerate()
        .map(|(i, n)| format!("{n}:/v{i}"))
        .collect();
    let (task_job, task_runner) = (format!("wrq.job={id}"), format!("wrq.runner={instance}"));
    let mut args = vec![
        "exec",
        &one_job,
        "docker",
        "run",
        "-d",
        "--name",
        &task,
        "--label",
        "test.forgejo=kill",
        "--label",
        &ci_label,
        "--label",
        &test_volume_label,
        "--label",
        "wrq.managed=true",
        "--label",
        "wrq.component=ci-task",
        "--label",
        &task_job,
        "--label",
        &task_runner,
        "--network",
        network,
        "--cpus",
        "1",
        "--memory",
        "64m",
    ];
    for mount in &mounts {
        args.extend(["-v", mount]);
    }
    args.extend([image, "sleep", "600"]);
    raw_docker(&args);
    raw_docker(&[
        "run",
        "-d",
        "--name",
        &docker_step,
        "--label",
        "test.forgejo=kill",
        "--label",
        &test_volume_label,
        "--network",
        network,
        "-v",
        &format!("{}:/a", names[0]),
        "-v",
        &format!("{}:/a-env", names[1]),
        image,
        "sleep",
        "600",
    ]);
    fake.handles.lock().unwrap().clear();
    let claimed_poll = fake.requests.load(Ordering::SeqCst);
    wait_for("polls after claim", || {
        fake.requests.load(Ordering::SeqCst) >= claimed_poll + 2
    });
    raw_docker(&["kill", &one_job]);
    wait_for("killed CI job to end", || {
        service.phase(&id) == Some(Phase::Ended)
    });
    let ended = service.jobs().into_iter().find(|job| job.id == id).unwrap();
    assert!(
        matches!(ended.outcome, Some(Outcome::Error(reason)) if reason.contains("one-job did not log a Forgejo task id"))
    );
    wait_for("task cleanup", || {
        [&task, &docker_step]
            .iter()
            .all(|name| docker(&["ps", "-aq", "--filter", &format!("name={name}")]).is_empty())
    });
    // A mount does not prove instance identity after teardown, even for an unused pair.
    let volumes = docker(&["volume", "ls", "-q"]);
    for name in &names {
        assert!(volumes.lines().any(|n| n == name), "{name}");
    }
    for container in [&other, &outside] {
        assert_ne!(
            docker(&["ps", "-q", "--filter", &format!("name={container}")]),
            ""
        );
    }
    assert_ne!(
        docker(&["ps", "-q", "--filter", &format!("name={owner}")]),
        ""
    );
    assert_ne!(
        docker(&[
            "network",
            "ls",
            "-q",
            "--filter",
            &format!("name={other_network}"),
        ]),
        ""
    );
    raw_docker(&["rm", "--force", &tenant]);
    // The by-name check above proves the owner runs; this adds that it carries the owner's label,
    // found by its own run label, never by the daemon-wide one.
    assert_ne!(
        docker(&[
            "ps",
            "--quiet",
            "--filter",
            "label=wrq.acceptance=33",
            "--filter",
            &format!("label={test_volume_label}"),
        ]),
        ""
    );
    // The runner removes the job's network after the task containers, so the cleanup wait above
    // can end before it.
    wait_for("job network removed", || {
        docker(&[
            "network",
            "ls",
            "-q",
            "--filter",
            &format!("name={network}"),
        ])
        .is_empty()
    });
    let saved: serde_json::Value = serde_json::to_value(
        wrq_runner::read_attempt_readonly(&root.join("attempts"), &id)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let report = saved["log"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|line| line["text"].as_str())
        .find(|text| text.contains("task may remain claimed"))
        .unwrap();
    let (removed, retained) = report.split_once("retained volumes").unwrap();
    assert!(removed.contains("removed volumes: none"), "{removed}");
    for name in &names[..5] {
        assert!(retained.contains(name.as_str()), "{name} is not reported");
        let created_at = raw_docker(&["volume", "inspect", "--format", "{{.CreatedAt}}", name]);
        assert!(
            saved["log"].as_array().unwrap().iter().any(|line| {
                line["text"].as_str().is_some_and(|text| {
                    text.contains(name) && text.contains(created_at.trim()) && text.contains(&task)
                })
            }),
            "missing volume provenance for {name}"
        );
    }
    assert!(saved["log"]
        .as_array()
        .unwrap()
        .iter()
        .any(|line| line["text"]
            .as_str()
            .is_some_and(|text| text.contains("task may remain claimed"))));
    fake.handles.lock().unwrap().push("kill-handle".into());
    let polled = fake.requests.load(Ordering::SeqCst);
    wait_for("repeated polls", || {
        fake.requests.load(Ordering::SeqCst) >= polled + 2
    });
    assert_eq!(service.jobs().len(), 1);
    service.stop();
    let recovered = wrq_runner::Runner::new(
        root.join("attempts"),
        wrq_runner::RunnerConfig {
            host: created.host.clone(),
            ..Default::default()
        },
    )
    .unwrap();
    recovered.poll(&id).unwrap();
    let replayed: serde_json::Value = serde_json::to_value(
        wrq_runner::read_attempt_readonly(&root.join("attempts"), &id)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        replayed["log"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|line| line["text"]
                .as_str()
                .is_some_and(|text| text.contains("task may remain claimed")))
            .count(),
        1
    );
}
