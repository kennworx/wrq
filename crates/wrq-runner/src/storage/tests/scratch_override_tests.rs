use std::path::{Path, PathBuf};

use serde_norway::{Mapping, Value};

use crate::scratch_override;

#[test]
fn ci_disposable_volumes_use_scratch_only_when_configured() {
    let compose: Value =
        serde_norway::from_str(include_str!("../../../../../docker.compose/clippy.yml")).unwrap();
    let jobs = wrq_core::JobFile::parse(include_str!("../../../../../.wrq.toml")).unwrap();
    let mounts = compose["services"]["job"]["volumes"].as_sequence().unwrap();
    assert!(mounts
        .iter()
        .any(|mount| mount.as_str() == Some("target:/work/target")));
    assert!(mounts
        .iter()
        .any(|mount| mount.as_str() == Some("tmp:/work/tmp")));
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().join("scratch");
    std::fs::create_dir(&root).unwrap();
    let root = std::fs::canonicalize(root).unwrap();
    for configured in [false, true] {
        let runner = crate::Runner::new(
            dir.path().join(format!("runner-{configured}")),
            crate::RunnerConfig {
                scratch_dir: configured.then(|| root.clone()),
                ..crate::RunnerConfig::default()
            },
        )
        .unwrap();
        for name in ["gate", "test", "clippy"] {
            let job = jobs.job(name).unwrap();
            assert!(!job
                .volumes
                .iter()
                .any(|volume| volume == "target" || volume == "tmp"));
            let request = crate::RunRequest {
                id: "run",
                tree: dir.path(),
                job,
                cpu_ids: &[0],
                args: &[],
                project: "wrq",
                worktree: "/wrq",
                owner: None,
                tests_pool: None,
            };
            let mut doc = compose.clone();
            let paths = runner.scratch_volume_override(&request, "project", &mut doc);
            if configured {
                let expected_len = if name == "gate" { 2 } else { 3 };
                assert_eq!(paths.len(), expected_len);
                for name in ["target", "tmp"] {
                    let expected = root.join(runner.instance()).join("project/run").join(name);
                    assert!(paths.contains(&expected));
                    assert_eq!(
                        doc["volumes"][name]["driver_opts"]["device"].as_str(),
                        expected.to_str()
                    );
                    assert_eq!(doc["volumes"][name]["driver"], "local");
                }
            } else {
                assert_eq!(paths.len(), 0);
                assert_eq!(doc["volumes"], compose["volumes"]);
            }
            assert_eq!(
                doc["volumes"]["cargo-registry"],
                compose["volumes"]["cargo-registry"]
            );
            assert_eq!(doc["volumes"]["sccache"], compose["volumes"]["sccache"]);
        }
    }
}

#[test]
fn a_job_with_scratch_false_keeps_its_volumes() {
    let file = wrq_core::JobFile::parse("[jobs.test]\nkind='container'\ncpus=1\nmemory='1g'\ntimeout='1m'\ncompose='c.yml'\nservice='job'\nscratch=false\n").unwrap();
    let job = file.job("test").unwrap();
    let volumes: Mapping = serde_norway::from_str("target:\n").unwrap();
    let (result, dirs) =
        scratch_override(&volumes, Path::new("/scratch"), "project", "run", |_, _| {
            job.scratch
        });
    assert_eq!((result, dirs), (volumes, Vec::new()));
}

#[test]
fn a_persistent_volume_is_left_alone() {
    let volumes: Mapping = serde_norway::from_str("cache: {}\ntarget: {}\n").unwrap();
    let (result, dirs) = scratch_override(
        &volumes,
        Path::new("/scratch"),
        "project",
        "run",
        |name, _| name != "cache",
    );
    assert_eq!(result[Value::from("cache")], volumes[Value::from("cache")]);
    assert_eq!(dirs, [PathBuf::from("/scratch/project/run/target")]);
}

#[test]
fn an_external_volume_is_left_alone() {
    let volumes: Mapping = serde_norway::from_str("shared:\n  external: true\n").unwrap();
    let (result, dirs) =
        scratch_override(&volumes, Path::new("/scratch"), "project", "run", |_, _| {
            true
        });
    assert_eq!((result, dirs), (volumes, Vec::new()));
}

#[test]
fn non_string_volume_keys_are_not_rewritten() {
    let volumes: Mapping = serde_norway::from_str("123: {}\n").unwrap();
    let (result, dirs) =
        scratch_override(&volumes, Path::new("/scratch"), "project", "run", |_, _| {
            true
        });
    assert_eq!((result, dirs), (volumes, Vec::new()));
}

#[test]
fn a_per_run_volume_gets_a_bind_device_under_the_scratch_dir() {
    let volumes: Mapping = serde_norway::from_str("target:\n").unwrap();
    let (result, dirs) =
        scratch_override(&volumes, Path::new("/scratch"), "project", "run", |_, _| {
            true
        });
    let target = &result[Value::from("target")];
    assert_eq!(target["driver"], "local");
    assert_eq!(target["driver_opts"]["type"], "none");
    assert_eq!(target["driver_opts"]["o"], "bind");
    assert_eq!(
        target["driver_opts"]["device"],
        "/scratch/project/run/target"
    );
    assert_eq!(dirs, [PathBuf::from("/scratch/project/run/target")]);
}
