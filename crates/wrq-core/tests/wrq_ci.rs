//! wrq's own root `.wrq.toml`: its CI recipes as jobs of the compose project `just ci` already uses.
use std::{collections::BTreeSet, fs, path::Path, time::Duration};
use wrq_core::{compose_override, Compose, JobFile, OverrideRequest};

fn root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn root_job_file_declares_the_ci_recipes_over_the_ci_compose_project() {
    let tree = root();
    let file = JobFile::parse(&fs::read_to_string(tree.join(".wrq.toml")).unwrap()).unwrap();
    for (name, service, command, timeout) in [
        ("clippy", "job", &["clippy"][..], 30 * 60),
        ("test", "job", &["test", "-E"][..], 45 * 60),
        ("gate", "job", &["gate"][..], 60 * 60),
    ] {
        let job = file.job(name).unwrap();
        assert_eq!(job.compose, Path::new("docker.compose/clippy.yml"));
        assert!(job.tools);
        assert_eq!(job.service, service);
        assert_eq!(job.command, command);
        assert_eq!(job.timeout, Duration::from_secs(timeout));
        assert_eq!(
            job.platforms.as_deref(),
            Some(&["linux/amd64".to_owned()][..])
        );
        assert_eq!(job.resources.cpus, 8);
        assert_eq!(job.resources.memory.bytes(), 8 << 30);
        let expected_volumes: &[&str] = if name == "gate" {
            &["cargo-registry", "sccache", "pnpm-store"]
        } else {
            &["cargo-registry", "sccache"]
        };
        assert_eq!(job.volumes, expected_volumes);
        let env = job.env.for_job("run-1");
        assert!(!env.values().contains_key("CI_TAG"));
        assert!(
            !env.values().contains_key("CI_CHECKOUT"),
            "no target volume is named after a checkout"
        );
        assert!(job.privileged_services.is_empty());

        let compose = Compose::load(&tree, &job.compose, &|path| fs::read_to_string(path)).unwrap();
        assert_eq!(
            compose.started_by(service).unwrap(),
            BTreeSet::from([service.to_owned()])
        );
        for volume in &job.volumes {
            assert!(compose.declares_volume(volume), "{volume}");
        }
        let yaml = compose_override(&OverrideRequest {
            job,
            compose: &compose,
            job_id: "run-1",
            project_name: "wrq-run-1",
            host: "test",
            cpu_ids: &[0, 1, 2, 3, 4, 5, 6, 7],
            args: &[],
            tests_pool: None,
        })
        .unwrap()
        .to_yaml()
        .unwrap();
        let doc: serde_norway::Value = serde_norway::from_str(&yaml).unwrap();
        let main = doc.get("services").unwrap().get(service).unwrap();
        assert_eq!(main.get("cpuset").unwrap().as_str(), Some("0-7"));
        assert_eq!(main.get("cpus").unwrap().as_u64(), Some(8));
    }
}

/// The shared caches are external; target and tmp are disposable. No Docker socket is mounted:
/// a test of the gate never reaches a real Docker, and `DOCKER_HOST` names an address nothing answers.
#[test]
fn the_ci_compose_project_has_shared_caches_and_disposable_volumes() {
    let text = fs::read_to_string(root().join("docker.compose/clippy.yml")).unwrap();
    let doc: serde_norway::Value = serde_norway::from_str(&text).unwrap();
    let volumes = doc.get("volumes").unwrap().as_mapping().unwrap();
    let declared: BTreeSet<_> = volumes
        .iter()
        .map(|(key, value)| {
            let name = key.as_str().unwrap();
            if matches!(name, "target" | "tmp" | "pnpm-store") {
                assert!(value.as_mapping().unwrap().is_empty());
            } else {
                assert_eq!(value.get("external").unwrap().as_bool(), Some(true));
                assert_eq!(value.get("name").unwrap().as_str(), Some(name));
            }
            name
        })
        .collect();
    assert_eq!(
        declared,
        BTreeSet::from(["cargo-registry", "sccache", "pnpm-store", "target", "tmp"])
    );
    for (service, body) in doc.get("services").unwrap().as_mapping().unwrap() {
        let mounts = body.get("volumes").unwrap().as_sequence().unwrap();
        for mount in mounts.iter().map(|m| m.as_str().unwrap()) {
            let source = mount.split(':').next().unwrap();
            assert!(
                declared.contains(source),
                "{service:?} mounts undeclared volume {mount}"
            );
        }
        let environment = body.get("environment").unwrap();
        assert_eq!(
            environment.get("DOCKER_HOST").unwrap().as_str(),
            Some("tcp://127.0.0.1:1"),
            "{service:?}"
        );
    }
    assert!(!text.contains(".sock"), "no service mounts a socket");
    assert!(text.contains("target:/work/target"));
    assert!(text.contains("tmp:/work/tmp"));
}
