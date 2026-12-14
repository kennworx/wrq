use crate::docker::Local;
use crate::image_records::{needed_for_versions, record_with_identity};
use crate::MockEngine;
use std::os::unix::fs::PermissionsExt as _;

const VERSION: &str = "1.0.0-1234567";

fn insert_runner_container(engine: &MockEngine, id: &str, name: &str, image: &str) {
    let inspect = serde_json::json!({
        "Id": id,
        "Name": format!("/{name}"),
        "Image": image,
        "State": {
            "Running": true,
            "Status": "running",
            "FinishedAt": "",
            "OOMKilled": false,
            "ExitCode": 0,
            "Error": ""
        },
        "Config": { "Image": image, "Labels": {}, "WorkingDir": "" },
        "HostConfig": {}
    });
    engine.insert_container(id, serde_json::to_vec(&inspect).unwrap(), 0);
}

fn run(image: &str, container: bool, supplied: bool) -> (serde_json::Value, tempfile::TempDir) {
    let engine = MockEngine::install();
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let id = if container {
        let id = "1".repeat(64);
        insert_runner_container(&engine, &id, "runner-test", image);
        id
    } else {
        "f".repeat(64)
    };
    let names = ["wrq-job:current", "wrq-tla:1", "wrq-quint:1"].map(str::to_owned);
    for name in &names {
        engine.image(name, root.path());
    }
    let path = root.path().join(format!("versions/{VERSION}.json"));
    if container && supplied {
        record_with_identity(&Local, root.path(), VERSION, &names, None, None, None).unwrap_err();
        assert!(!path.exists());
    }
    let result = record_with_identity(
        &Local,
        root.path(),
        VERSION,
        &names,
        supplied.then_some(id.as_str()),
        supplied.then(|| format!("0::/docker/{id}\n")).as_deref(),
        None,
    );
    let json = if result.is_ok() {
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()
    } else {
        assert!(!path.exists());
        serde_json::Value::Null
    };
    (json, root)
}

#[test]
fn the_launcher_identity_is_the_image_id_of_the_runners_own_container() {
    let image = format!("sha256:{}", "a".repeat(64));
    let (record, root) = run(&image, true, true);
    assert_eq!(record["needed"]["wrq-launcher"], image);
    let (needed, _) = crate::retention_records(root.path(), &[VERSION.into()]).unwrap();
    assert_eq!(needed.by_version[VERSION].len(), 4);
}
#[test]
fn slow_large_inventory_publishes_a_complete_record_for_retention() {
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let id = "2".repeat(64);
    let names = ["wrq-job:current", "wrq-tla:1", "wrq-quint:1"].map(str::to_owned);
    let versions = [VERSION.to_owned()];
    assert!(crate::retention_records(root.path(), &versions).is_err());
    let original = bin.join("original");
    std::fs::write(
        &original,
        format!(
            "#!/bin/sh\nif [ \"$1\" = container ] && [ \"$2\" = inspect ]; then\n  printf '[{{\"Id\":\"{id}\",\"Image\":\"{image}\",\"State\":{{\"Running\":true,\"Status\":\"running\",\"FinishedAt\":\"\",\"OOMKilled\":false,\"ExitCode\":0,\"Error\":\"\"}},\"Config\":{{\"Image\":\"{image}\",\"Labels\":{{}},\"WorkingDir\":\"\"}}}}]\\n'\n  exit 0\nfi\nexit 1\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&original, std::fs::Permissions::from_mode(0o755)).unwrap();
    let docker = bin.join("docker");
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../wrq-cli/tests/support/slow-inventory.sh"
    );
    std::fs::write(
        &docker,
        format!(
            "#!/bin/sh\nWRQ_ROOT='{}' exec sh '{fixture}' '{}' \"$@\"\n",
            root.path().display(),
            original.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(&old_path));
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    std::fs::write(root.path().join("inventory-release"), "").unwrap();
    record_with_identity(
        &Local,
        root.path(),
        VERSION,
        &names,
        Some(&id),
        Some(&format!("0::/docker/{id}\n")),
        None,
    )
    .unwrap();
    let (needed, _) = crate::retention_records(root.path(), &versions).unwrap();
    for id in [1000, 2000, 3000] {
        assert!(needed.by_version[VERSION].contains(&format!("sha256:{id:064}")));
    }
    assert!(needed.by_version[VERSION].contains(&image));
    assert_eq!(
        std::fs::read_to_string(root.path().join("inventory-calls")).unwrap(),
        "100\n".repeat(30)
    );
    let inspect = || crate::docker::inspect_images(&[image.clone()]);
    std::fs::write(&docker, "#!/bin/sh\nprintf 'bad JSON'\n").unwrap();
    assert!(inspect()
        .unwrap_err()
        .to_string()
        .contains("invalid image inspection JSON"));
    std::fs::write(&docker, "#!/bin/sh\nsleep 1\n").unwrap();
    let error = crate::docker::with_read_deadline(std::time::Duration::from_millis(20), inspect)
        .unwrap_err();
    assert!(error.to_string().contains("still running"), "{error}");
    std::env::set_var("PATH", old_path);
}

#[test]
fn another_containers_hostname_is_not_self_identity() {
    let engine = MockEngine::install();
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let id = "3".repeat(64);
    insert_runner_container(&engine, &id, "other", &image);
    for (version, cgroup) in [
        ("1.0.0", "0::/\n".to_owned()),
        ("2.0.0", format!("0::/docker/{}\n", "b".repeat(64))),
    ] {
        record_with_identity(
            &Local,
            root.path(),
            version,
            &[],
            Some(&id),
            Some(&cgroup),
            None,
        )
        .unwrap_err();
        assert!(!root
            .path()
            .join(format!("versions/{version}.json"))
            .exists());
    }
}

#[test]
fn self_identity_requires_exact_runtime_evidence() {
    let id = "a".repeat(64);
    let other = "b".repeat(64);
    let check = crate::image_records::self_id_matches;
    let mount = format!("42 1 0:1 /var/lib/containers/storage/overlay-containers/{id}/userdata/hostname /etc/hostname rw - ext4 /dev/sda rw");
    let docker_mount = format!(
        "42 1 0:1 /var/lib/docker/containers/{id}/hostname /etc/hostname rw - ext4 /dev/sda rw"
    );
    let short = "aaaaaaaaaaaa";
    assert!(check(short, None, Some(&mount)));
    assert!(check(short, None, Some(&docker_mount)));
    assert!(check(
        short,
        Some(&format!("0::/system.slice/libpod-{id}.scope")),
        None
    ));
    assert!(check(
        short,
        Some(&format!("0::/system.slice/docker-{id}.scope")),
        None
    ));
    assert!(!check(short, Some("0::/"), None));
    assert!(!check(
        short,
        Some(&format!("0::/docker/{other}")),
        Some(&mount)
    ));
    assert!(!check(
        short,
        Some(&format!("0::/docker/{id}/nested")),
        None
    ));
    assert!(!check(
        short,
        None,
        Some(&mount.replace("/etc/hostname", "/elsewhere"))
    ));
    assert!(!check(
        short,
        None,
        Some(&mount.replace("overlay-containers", "other"))
    ));
}

#[test]
fn a_runner_outside_a_container_records_no_launcher() {
    assert!(run("unused", false, false).0["needed"]["wrq-launcher"].is_null());
}
#[test]
fn a_failed_self_inspect_records_no_launcher() {
    assert!(run("unused", false, true).0["needed"]["wrq-launcher"].is_null());
}
#[test]
fn a_noncanonical_image_id_is_refused_as_a_launcher_identity() {
    assert!(run("sha256:abc", true, true).0["needed"]["wrq-launcher"].is_null());
}
#[test]
fn a_record_with_a_launcher_passes_the_fail_closed_lookup() {
    let image = format!("sha256:{}", "a".repeat(64));
    let (mut json, root) = run(&image, true, true);
    let names: Vec<String> = ["wrq-job:current", "wrq-tla:1", "wrq-quint:1"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    for name in &names {
        json["needed"][name] = image.clone().into();
    }
    json["expected"] = serde_json::json!(names);
    assert_eq!(json["version"], VERSION);
    std::fs::write(
        root.path().join(format!("versions/{VERSION}.json")),
        json.to_string(),
    )
    .unwrap();
    let needed = needed_for_versions(root.path(), &[VERSION.into()], &names).unwrap();
    let entry = wrq_core::ImageInfo {
        id: image.clone(),
        managed: true,
        component: "runner-image".into(),
        version: Some("0.9.0".into()),
        content: None,
        tags: vec!["runner:old".into()],
    };
    let plan = wrq_core::plan_image_prune(
        &[entry],
        &needed.by_version,
        VERSION,
        None,
        1,
        &std::collections::HashSet::<String>::new(),
        &[],
        &wrq_core::Eligibility {
            recorded_versions: [("0.9.0".into(), [image].into())].into(),
            keep: Default::default(),
        },
    );
    assert_eq!(plan.keep[0].1, wrq_core::ImagePruneReason::Needed);
    assert_eq!(plan.remove, []);
}
