//! Exercise the shipped example through submission, admission and the real runner.
#![expect(
    clippy::indexing_slicing,
    reason = "inspect assertions require these fixture fields"
)]

use super::Fixture;
use std::{
    fs,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};
use wrq_runner::{Attempt, Outcome};

fn docker(args: &[&str]) -> String {
    let output = Command::new("timeout")
        .args(["600", "docker"])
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

struct Example {
    fixture: Fixture,
    ids: Vec<String>,
}

impl Example {
    fn new(allowed: bool) -> Self {
        let fixture = Fixture::on_real_docker(&format!(
            "allow_privileged={allowed}\n[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1GiB'\nmin_free_percent=0\n[storage]\nshared_volumes=['registry','target']"
        ));
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/compose-db");
        fs::create_dir(fixture.root().join("docker.compose")).unwrap();
        for file in [
            ".wrq.toml",
            ".dockerignore",
            "job.sh",
            "docker.compose/ci.yml",
            "docker.compose/db.yml",
            "docker.compose/ci.Dockerfile",
        ] {
            fs::copy(source.join(file), fixture.root().join(file)).unwrap();
        }
        Self {
            fixture,
            ids: Vec::new(),
        }
    }

    fn submit(&mut self, name: &str) -> String {
        let output = self
            .fixture
            .cmd(&["submit", name, "--", "hold"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let id = String::from_utf8(output.stdout).unwrap().trim().to_owned();
        self.ids.push(id.clone());
        id
    }

    fn containers(id: &str) -> String {
        docker(&[
            "ps",
            "--all",
            "--quiet",
            "--filter",
            &format!("label=wrq.job={id}"),
        ])
    }

    fn inspect_ready(&self, id: &str, privileged: bool) -> (String, String) {
        let deadline = Instant::now() + Duration::from_secs(240);
        loop {
            let output = self.fixture.cmd(&["status", "--json"]).output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let jobs: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_ne!(
                jobs[0]["phase"], "Ended",
                "job ended before inspection: {jobs}"
            );
            let ids = Self::containers(id);
            if !ids.is_empty() {
                let mut args = vec!["inspect"];
                args.extend(ids.lines());
                let values: Vec<serde_json::Value> = serde_json::from_str(&docker(&args)).unwrap();
                let service = if privileged { "job-dtest" } else { "job-pg" };
                let main = values
                    .iter()
                    .find(|v| v["Config"]["Labels"]["com.docker.compose.service"] == service);
                let db = values
                    .iter()
                    .find(|v| v["Config"]["Labels"]["com.docker.compose.service"] == "db");
                if let (Some(main), Some(db)) = (main, db) {
                    if main["State"]["Health"]["Status"] == "healthy" {
                        assert_eq!(values.len(), 2, "unselected services started");
                        assert_eq!(db["State"]["Health"]["Status"], "healthy");
                        for (value, memory) in [(main, 384), (db, 384)] {
                            assert_eq!(value["HostConfig"]["CpusetCpus"], "0-1");
                            assert_eq!(value["HostConfig"]["NanoCpus"], 2_000_000_000_u64);
                            assert_eq!(value["HostConfig"]["Memory"], memory * 1024 * 1024);
                            assert_eq!(value["HostConfig"]["CpuShares"], 128);
                        }
                        assert_eq!(main["HostConfig"]["Privileged"], privileged);
                        assert_eq!(
                            main["Config"]["Entrypoint"],
                            serde_json::json!(["sh", "-eu", "/work/job.sh", "--compose-db"])
                        );
                        assert_eq!(main["Config"]["Cmd"], serde_json::json!(["gate", "hold"]));
                        let mounts = main["Mounts"].as_array().unwrap();
                        let input = mounts
                            .iter()
                            .find(|m| m["Destination"] == "/input")
                            .unwrap();
                        assert_eq!(input["Source"], "/dev/null");
                        assert_eq!(input["RW"], true);
                        assert_eq!(
                            docker(&[
                                "exec",
                                main["Id"].as_str().unwrap(),
                                "cat",
                                "/work/result.txt"
                            ]),
                            "database-ready"
                        );
                        if privileged {
                            assert_eq!(
                                jobs[0]["privileged_services"],
                                serde_json::json!([service])
                            );
                            let status = self.fixture.cmd(&["status"]).output().unwrap();
                            assert!(String::from_utf8_lossy(&status.stdout)
                                .contains("privileged=job-dtest"));
                        }
                        return (
                            main["Id"].as_str().unwrap().into(),
                            main["Image"].as_str().unwrap().into(),
                        );
                    }
                }
            }
            assert!(
                Instant::now() < deadline,
                "example never became ready: {jobs}"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
        }
    }

    fn finish(&self, id: &str, container: &str, image: &str) {
        // Record all mounted volumes, including anonymous volumes from image metadata.
        let containers = Self::containers(id);
        let mut args = vec!["inspect"];
        args.extend(containers.lines());
        let live: Vec<serde_json::Value> = serde_json::from_str(&docker(&args)).unwrap();
        let mounted: Vec<_> = live
            .iter()
            .flat_map(|value| value["Mounts"].as_array().unwrap())
            .filter_map(|mount| mount["Name"].as_str())
            .collect();
        assert!(
            mounted.len() >= 4,
            "caches, exchange and database storage must be mounted"
        );
        docker(&["exec", container, "touch", "/exchange/release"]);
        let output = self.fixture.cmd(&["wait", id]).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let directory = self.fixture.root().join("state/attempts").join(id);
        assert_eq!(
            fs::read_to_string(directory.join("outputs/result.txt")).unwrap(),
            "database-ready\n"
        );
        let attempt: Attempt = wrq_runner::read_attempt_readonly(
            directory.parent().unwrap(),
            directory.file_name().unwrap().to_str().unwrap(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(attempt.outcome, Some(Outcome::Passed));
        assert!(attempt.cleaned);
        assert!(attempt.built_images.is_empty(), "{attempt:?}");
        // The build belongs to this runner, not the attempt. It can serve the next job.
        let runner =
            fs::read_to_string(self.fixture.root().join("state/attempts/runner-id")).unwrap();
        assert!(docker(&[
            "image",
            "ls",
            "--quiet",
            "--no-trunc",
            "--filter",
            &format!("label=wrq.image.runner={}", runner.trim()),
        ])
        .lines()
        .any(|id| id == image));
        assert_eq!(Self::containers(id), "");
        assert_eq!(
            docker(&[
                "network",
                "ls",
                "--quiet",
                "--filter",
                &format!("label=wrq.job={id}")
            ]),
            ""
        );
        let volumes = docker(&[
            "volume",
            "ls",
            "--quiet",
            "--filter",
            &format!("label=wrq.job={id}"),
        ]);
        let mut kept: Vec<_> = volumes.lines().collect();
        kept.sort_unstable();
        let registry = format!("wrq-shaped-registry-{id}");
        let target = format!("wrq-shaped-target-{id}");
        assert_eq!(kept, [registry.as_str(), target.as_str()]);
        let remaining = docker(&["volume", "ls", "--quiet"]);
        for volume in mounted {
            assert_eq!(
                remaining.lines().any(|name| name == volume),
                kept.contains(&volume),
                "volume {volume}"
            );
        }
        for volume in kept {
            let value: serde_json::Value =
                serde_json::from_str(&docker(&["volume", "inspect", volume])).unwrap();
            assert_eq!(value[0]["Labels"]["wrq.persistent"], "true");
            assert_eq!(
                value[0]["Labels"]["wrq.source.worktree"],
                self.fixture.root().to_str().unwrap()
            );
        }
    }
}

impl Drop for Example {
    fn drop(&mut self) {
        for id in &self.ids {
            let _cancel = self.fixture.cmd(&["cancel", id]).output();
            let _wait = self.fixture.cmd(&["wait", id]).output();
            for volume in [
                format!("wrq-shaped-registry-{id}"),
                format!("wrq-shaped-target-{id}"),
            ] {
                // The job's own persistent volume carries its unique job id; a volume of that name
                // without it is somebody else's and stays.
                let _removed = crate::owned::remove_if_labelled(
                    "volume",
                    &volume,
                    &[("wrq.managed", "true"), ("wrq.job", id)],
                );
            }
        }
    }
}

#[test]
pub(super) fn docker_compose_db_job_output_limits_and_cleanup() {
    if !super::e2e_guard::allowed() {
        return;
    }
    let mut example = Example::new(false);
    let id = example.submit("gate");
    let (container, image) = example.inspect_ready(&id, false);
    example.finish(&id, &container, &image);
}

#[test]
pub(super) fn docker_compose_db_privileged_refusals_and_accepted_job() {
    if !super::e2e_guard::allowed() {
        return;
    }
    for (declared, allowed, missing) in [
        (false, false, "job-file declaration and host switch"),
        (false, true, "job-file declaration"),
        (true, false, "host switch"),
        (true, true, ""),
    ] {
        let mut example = Example::new(allowed);
        if !declared {
            let path = example.fixture.root().join(".wrq.toml");
            fs::write(
                &path,
                fs::read_to_string(&path)
                    .unwrap()
                    .replace("privileged = true", "privileged = false"),
            )
            .unwrap();
        }
        if missing.is_empty() {
            let id = example.submit("dtest");
            let (container, image) = example.inspect_ready(&id, true);
            example.finish(&id, &container, &image);
        } else {
            let output = example.fixture.cmd(&["submit", "dtest"]).output().unwrap();
            assert_eq!(output.status.code(), Some(64));
            let error = String::from_utf8(output.stderr).unwrap();
            assert_eq!(error.lines().count(), 1, "{error}");
            assert!(
                error.contains(&format!(
                    "service `job-dtest` is privileged: missing {missing};"
                )),
                "{error}"
            );
            let status = example
                .fixture
                .cmd(&["ls", "--all", "--json"])
                .output()
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&status.stdout).unwrap(),
                serde_json::json!([])
            );
            example.fixture.assert_resources(false);
        }
    }
}
