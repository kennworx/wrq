use crate::{
    docker::{claimed, image_removal_error},
    Error,
};

#[test]
fn inspect_one_distinguishes_present_and_confirmed_absent() {
    use crate::docker::{inspect_one, Seen};
    use crate::engine::container_engine::{with_engine, ContainerEngine as _, MockEngine};
    let engine = std::sync::Arc::new(MockEngine::new());
    let id = "probe-123";
    engine.insert_container(
        id,
        serde_json::json!({
            "Id": id,
            "Name": "/probe",
            "State": { "Status": "created", "Running": false, "FinishedAt": "", "ExitCode": 0, "OOMKilled": false, "Error": "", "Pid": 0 },
            "Config": { "Labels": {}, "WorkingDir": "" }
        })
        .to_string(),
        0,
    );
    with_engine(std::sync::Arc::clone(&engine), || {
        assert!(matches!(inspect_one(id), Seen::Present(container) if container.id == id));
        assert!(engine
            .remove_container(id, true, false, std::time::Duration::from_secs(1))
            .unwrap());
        assert!(matches!(inspect_one(id), Seen::Absent { confirmed: true }));
    });
}

#[test]
fn inspect_one_other_errors_and_timeouts_are_unknown() {
    use crate::docker::{inspect_one_within, Seen};
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let root = dir.path().canonicalize().unwrap();
    let shim = root.join("docker");
    let old_path = std::env::var_os("PATH");
    let old_sock = std::env::var_os("WRQ_CONTAINER_SOCKET");
    let mut new_path = std::ffi::OsString::from(root.as_os_str());
    if let Some(ref existing) = old_path {
        new_path.push(":");
        new_path.push(existing);
    }
    std::env::set_var("PATH", &new_path);
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let check = |script: &str, bound: Duration| {
        fs::write(&shim, script).unwrap();
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(inspect_one_within("abc", bound), Seen::Unknown(_)));
    };
    check(
        "#!/bin/sh\necho daemon unavailable >&2\nexit 1\n",
        Duration::from_secs(1),
    );
    check(
        "#!/bin/sh\necho 'Error: No such container: other' >&2\nexit 1\n",
        Duration::from_secs(1),
    );
    check("#!/bin/sh\necho '[]'\n", Duration::from_secs(1));
    check("#!/bin/sh\necho invalid\n", Duration::from_secs(1));
    check("#!/bin/sh\nexec sleep 5\n", Duration::from_millis(50));
    match old_path {
        Some(p) => std::env::set_var("PATH", p),
        None => std::env::remove_var("PATH"),
    }
    match old_sock {
        Some(s) => std::env::set_var("WRQ_CONTAINER_SOCKET", s),
        None => std::env::remove_var("WRQ_CONTAINER_SOCKET"),
    }
}

#[test]
fn image_removal_defers_known_sharing_conflicts_and_reports_other_faults() {
    for message in [
        "dependent child images",
        "image is in use by a container",
        "image is referenced in multiple repositories",
        "unable to delete by ID with more than one tag",
    ] {
        assert!(!image_removal_error(Error::Docker(message.into())).unwrap());
    }
    assert!(matches!(
        image_removal_error(Error::Docker("daemon unavailable".into())),
        Err(Error::Docker(message)) if message == "daemon unavailable"
    ));
}

#[test]
fn image_inspection_parses_tags_labels_and_dangling_images() {
    use crate::docker::parse_image_inspection;
    let images = parse_image_inspection(r#"[{"Id":"sha256:one","Size":123,"RepoTags":["wrq:old","wrq:new"],"RepoDigests":["example@sha256:abc"],"Config":{"Labels":{"wrq.managed":"true"}}},{"Id":"sha256:two","RepoTags":null,"RepoDigests":null,"Config":{"Labels":null}}]"#).unwrap();
    assert_eq!(images[0].repo_tags, ["wrq:old", "wrq:new"]);
    assert_eq!(images[0].labels["wrq.managed"], "true");
    assert_eq!(images[0].size, 123);
    assert_eq!(images[0].repo_digests, ["example@sha256:abc"]);
    assert!(images[1].repo_digests.is_empty());
    assert_eq!(images[1].size, 0);
    assert_eq!(images[1].repo_tags, Vec::<String>::new());
    assert!(images[1].labels.is_empty());
}

#[test]
fn image_ids_include_stopped_containers() {
    let ids = crate::docker::parse_container_images(
        "{\"Image\":\"sha256:stopped\"}\n{\"Image\":\"sha256:running\"}\n",
    )
    .unwrap();
    assert!(ids.contains("sha256:stopped"));
    assert!(ids.contains("sha256:running"));
}

#[test]
fn an_image_referenced_by_tag_by_a_container_is_in_use() {
    let used = crate::docker::container_image_references(
        ["{\"Image\":\"sha256:original\",\"Config\":{\"Image\":\"wrq-old:latest\"}}"].into_iter(),
        |names| {
            assert_eq!(names, ["wrq-old:latest"]);
            Ok(vec!["sha256:current".into()])
        },
    )
    .unwrap();
    assert!(used.contains("sha256:original"));
    assert!(used.contains("sha256:current"));
}

#[test]
fn an_image_referenced_by_id_is_in_use() {
    let used = crate::docker::container_image_references(
        ["{\"Image\":\"sha256:original\",\"Config\":{\"Image\":\"sha256:original\"}}"].into_iter(),
        |_| Ok(vec!["sha256:original".into()]),
    )
    .unwrap();
    assert!(used.contains("sha256:original"));
}

#[test]
fn container_image_references_accepts_null_config_and_null_fields_from_podman() {
    let used = crate::docker::container_image_references(
        [
            "{\"Image\":\"sha256:podman1\",\"ImageID\":null,\"Config\":null}",
            "{\"Image\":null,\"ImageID\":\"sha256:podman2\",\"Config\":{\"Image\":null}}",
        ]
        .into_iter(),
        |names| {
            assert!(names.is_empty());
            Ok(vec![])
        },
    )
    .unwrap();
    assert!(used.contains("sha256:podman1"));
    assert!(used.contains("sha256:podman2"));
}

#[test]
fn a_container_with_an_unresolvable_image_name_protects_images_with_that_name() {
    let used = crate::docker::container_image_references(
        ["{\"Image\":\"sha256:original\",\"Config\":{\"Image\":\"wrq-old:latest\"}}"].into_iter(),
        |_| Ok(vec![]),
    )
    .unwrap();
    let mut image = crate::docker::ImageInfo {
        id: "sha256:other".into(),
        size: 0,
        created: Some("1970-01-01T00:00:01Z".into()),
        repo_tags: vec!["wrq-old:latest".into()],
        repo_digests: vec![],
        labels: std::collections::BTreeMap::default(),
    };
    assert_eq!(
        crate::image_inventory::qualifies(
            &image,
            wrq_core::UnixMillis::from_millis(100_000),
            std::time::Duration::ZERO,
            false,
            &used,
            &std::collections::BTreeSet::default()
        ),
        crate::image_inventory::Verdict::Skip(crate::image_inventory::Reason::InUse)
    );
    image.repo_tags = vec!["wrq-other:latest".into()];
    assert_eq!(
        crate::image_inventory::qualifies(
            &image,
            wrq_core::UnixMillis::from_millis(100_000),
            std::time::Duration::ZERO,
            false,
            &used,
            &std::collections::BTreeSet::default()
        ),
        crate::image_inventory::Verdict::Remove
    );
}

#[test]
fn local_images_are_inspected_and_removed_through_mock_engine() {
    use crate::docker::{Docker, ImageRemoval, Local};
    use crate::engine::container_engine::{with_engine, MockEngine};
    let engine = std::sync::Arc::new(MockEngine::new());
    engine.insert_image(
        "sha256:one",
        serde_json::json!({
            "Id": "sha256:one",
            "Size": 100,
            "RepoTags": ["wrq:one", "wrq:two"],
            "RepoDigests": [],
            "Config": { "Labels": {} }
        }),
    );
    engine.insert_image(
        "wrq:other",
        serde_json::json!({
            "Id": "sha256:other",
            "Size": 200,
            "RepoTags": ["wrq:other"],
            "RepoDigests": [],
            "Config": { "Labels": {} }
        }),
    );
    engine.insert_container(
        "stopped",
        serde_json::json!({ "Id": "stopped", "Image": "sha256:one", "Config": { "Image": "sha256:one" } })
            .to_string(),
        0,
    );
    engine.insert_container(
        "other",
        serde_json::json!({ "Id": "other", "Image": "sha256:other", "Config": { "Image": "wrq:other" } })
            .to_string(),
        0,
    );
    with_engine(std::sync::Arc::clone(&engine), || {
        let images = Local.list_images().unwrap();
        assert_eq!(images.len(), 2);
        let image = images
            .iter()
            .find(|image| image.repo_tags.iter().any(|tag| tag == "wrq:one"))
            .unwrap();
        assert_eq!(image.repo_tags.len(), 2);
        let used = Local.images_in_use().unwrap();
        assert!(images.iter().all(|image| used.contains(&image.id)));
        assert_eq!(
            Local.remove_image_by_id("missing").unwrap(),
            ImageRemoval::NotFound
        );
        assert_eq!(
            Local.remove_image_by_id(&image.id).unwrap(),
            ImageRemoval::Removed
        );
        assert_eq!(
            Local.remove_image_by_id(&image.id).unwrap(),
            ImageRemoval::NotFound
        );
    });
}

#[test]
fn inventory_skips_vanished_objects_but_propagates_other_errors() {
    use crate::docker::inspect_inventory;
    for kind in ["image", "container"] {
        let ids = vec!["gone".into(), "present".into()];
        let inspect = |ids: &[String]| {
            if ids.iter().any(|id| id == "gone") {
                Err(Error::Docker(format!("No such {kind}: gone")))
            } else {
                Ok(vec![ids.join("\n")])
            }
        };
        let serial: Vec<_> = ids
            .iter()
            .filter_map(|id| inspect(std::slice::from_ref(id)).ok())
            .flatten()
            .collect();
        let values = inspect_inventory(kind, &ids, inspect).unwrap();
        assert_eq!(values, serial);
        assert_eq!(values, ["present"]);
        let error = inspect_inventory(kind, &ids, |batch| {
            if batch == ["present"] {
                Err(Error::Docker("daemon unavailable".into()))
            } else {
                inspect(batch)
            }
        })
        .unwrap_err();
        assert!(error.to_string().contains("daemon unavailable"));
        let mut attempts = 0;
        let retried = inspect_inventory(kind, &ids[1..], |batch| {
            attempts += 1;
            if attempts == 1 {
                return Err(Error::Docker("transient inspection failure".into()));
            }
            inspect(batch)
        })
        .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(retried, ["present"]);
    }
}

const MINE: [(&str, &str); 3] = [("wrq.runner", "me"), ("wrq.job", "j"), ("wrq.host", "h")];

#[test]
fn a_name_is_claimed_only_when_the_volume_is_this_runners_and_this_jobs() {
    let owner = |runner: &str, job: &str| {
        let labels = serde_json::json!({"wrq.runner": runner, "wrq.job": job});
        move || Ok(labels.clone())
    };
    assert!(claimed(owner("me", "j"), &MINE).unwrap());
    assert!(!claimed(owner("them", "j"), &MINE).unwrap());
    assert!(!claimed(owner("me", "other"), &MINE).unwrap());
    assert!(!claimed(|| Ok(serde_json::Value::Null), &MINE).unwrap());
}

#[test]
fn a_volume_removed_by_its_owner_meanwhile_is_created_again() {
    let mut asked = 0;
    let claim = claimed(
        || {
            asked += 1;
            if asked < 3 {
                Err(Error::Docker("no such volume".into()))
            } else {
                Ok(serde_json::json!({"wrq.runner": "me", "wrq.job": "j"}))
            }
        },
        &MINE,
    );
    assert!(claim.unwrap());
    assert_eq!(asked, 3);
    let mut asked = 0;
    let fault = claimed(
        || {
            asked += 1;
            Err(Error::Docker("daemon down".into()))
        },
        &MINE,
    );
    assert_eq!(fault.unwrap_err().to_string(), "daemon down");
    assert_eq!(asked, 3);
}

#[test]
fn forgejo_task_names_require_a_complete_numeric_id() {
    assert!(!crate::docker::forgejo_task_name("wrq-runner"));
    assert!(crate::docker::forgejo_task_name("FORGEJO-ACTIONS-TASK-42"));
    assert!(crate::docker::forgejo_task_name(
        "FORGEJO-ACTIONS-TASK-42_WORKFLOW-abc_JOB-x"
    ));
    assert!(crate::docker::forgejo_task_name(
        "FORGEJO-ACTIONS-TASK-42-WORKFLOW-abc"
    ));
    assert!(!crate::docker::forgejo_task_name(
        "FORGEJO-ACTIONS-TASK-42other"
    ));
    assert!(!crate::docker::forgejo_task_name(
        "FORGEJO-ACTIONS-TASK-_WORKFLOW-x"
    ));
}

#[test]
fn removing_an_object_that_is_already_gone_counts_as_removed() {
    use crate::docker::{Docker, ImageRemoval, Local};
    use crate::engine::container_engine::{with_engine, MockEngine};
    let engine = std::sync::Arc::new(MockEngine::new());
    with_engine(engine, || {
        Local.remove("container", "vanished").unwrap();
        assert_eq!(
            Local.remove_image_by_id("vanished").unwrap(),
            ImageRemoval::NotFound
        );
    });
}

#[test]
fn engine_docker_helpers_cover_missing_and_edge_paths() {
    use crate::docker::{command, remove, remove_unused_image, words, Docker, Local};
    use crate::engine::container_engine::{with_engine, MockEngine};

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let f = dir.path().join("hello.txt");
    std::fs::write(&f, b"hi").unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("a.txt"), b"a").unwrap();

    let engine = std::sync::Arc::new(MockEngine::new());
    engine.insert_image(
        "multi",
        serde_json::json!({ "Id": "sha256:multi", "RepoTags": ["a:1", "b:2"] }),
    );
    engine.insert_image(
        "used",
        serde_json::json!({ "Id": "sha256:used", "RepoTags": ["u:1"] }),
    );
    engine.insert_image(
        "by-tag",
        serde_json::json!({ "Id": "sha256:by-tag", "RepoTags": ["t:1"] }),
    );
    engine.insert_container(
        "c-tag",
        br#"{"Id":"c-tag","Image":"t:1","ImageID":"sha256:other"}"#,
        0,
    );
    engine.insert_container(
        "c-u",
        br#"{"Id":"c-u","Image":"sha256:used","Config":{"Image":"u:1"}}"#,
        0,
    );
    with_engine(std::sync::Arc::clone(&engine), || {
        // Local::untag_image
        Local.untag_image("sha256:missing").unwrap();

        // engine_container_lifecycle
        command(&words(&["pause", "c-u"])).unwrap();
        command(&words(&["unpause", "c-u"])).unwrap();
        command(&words(&["stop", "c-u"])).unwrap();
        command(&words(&["stop", "-t", "2", "c-u"])).unwrap();

        // engine_volume_inspect & engine_image_inspect_id missing paths
        assert!(command(&words(&["volume", "inspect", "no-vol"])).is_err());
        assert!(command(&words(&[
            "image", "inspect", "--format", "{{.Id}}", "no-img"
        ]))
        .is_err());

        // remove_unused_image_via_engine: missing, multi-tag, in-use
        assert!(remove_unused_image("no-such-img", || Ok(false)).unwrap());
        assert!(!remove_unused_image("sha256:multi", || Ok(true)).unwrap());
        assert!(!remove_unused_image("sha256:used", || Ok(true)).unwrap());
        assert!(!remove_unused_image("sha256:by-tag", || Ok(true)).unwrap());

        // engine_container_rm & docker::remove & Local::remove
        command(&words(&["rm", "-f", "-v", "c-u"])).unwrap();
        command(&words(&["rm", "-f", "c-u"])).unwrap();
        command(&words(&["container", "rm", "-f", "c-u"])).unwrap();
        remove("container", "c-u").unwrap();
        Local.remove("container", "c-u").unwrap();
        Local.remove("volume", "v-gone").unwrap();
        Local.remove("network", "n-gone").unwrap();
        Local.remove("image", "i-gone").unwrap();

        // command_reaped over-limit before, after, and timeout
        let args = words(&["info", "--format", "{{.DockerRootDir}}"]);
        assert_eq!(
            crate::docker::command_reaped(
                &args,
                std::time::Duration::from_secs(5),
                std::time::Duration::from_millis(10),
                &mut || Ok(true),
            )
            .unwrap_err()
            .kind(),
            std::io::ErrorKind::FileTooLarge
        );
        let mut calls = 0;
        assert_eq!(
            crate::docker::command_reaped(
                &args,
                std::time::Duration::from_secs(5),
                std::time::Duration::from_millis(10),
                &mut || {
                    calls += 1;
                    Ok(calls > 1)
                },
            )
            .unwrap_err()
            .kind(),
            std::io::ErrorKind::FileTooLarge
        );
        assert_eq!(
            crate::docker::command_reaped(
                &args,
                std::time::Duration::ZERO,
                std::time::Duration::from_millis(10),
                &mut || Ok(false),
            )
            .unwrap_err()
            .kind(),
            std::io::ErrorKind::TimedOut
        );
    });

    // Docker extracts into an existing directory. The archive must supply a new destination name.
    for (source, dest, target, extracted, expected) in [
        (&sub.join("."), "/job", "/job", "a.txt", "a"),
        (&sub, "/job/", "/job/", "sub/a.txt", "a"),
        (
            &sub,
            "/job/state/recover",
            "/job/state",
            "recover/a.txt",
            "a",
        ),
        (&f, "/job/", "/job/", "hello.txt", "hi"),
        (&f, "/job/input", "/job", "input", "hi"),
    ] {
        let (bytes, upload) = crate::docker::tar_for_cp_to_container(
            &source.to_string_lossy(),
            &format!("c:{dest}"),
            dest,
        )
        .unwrap();
        assert_eq!(upload, target);
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        tar::Archive::new(bytes.as_slice())
            .unpack(root.path())
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.path().join(extracted)).unwrap(),
            expected
        );
    }
}

#[test]
fn docker_upload_sends_sparse_executables_as_regular_files() {
    use std::io::{Read, Seek, SeekFrom, Write};

    std::fs::create_dir_all("../../tmp").unwrap();
    let mut file = tempfile::NamedTempFile::new_in("../../tmp").unwrap();
    file.write_all(b"head").unwrap();
    file.seek(SeekFrom::Start(65536)).unwrap();
    file.write_all(b"tail").unwrap();

    let (bytes, _) = crate::docker::tar_for_cp_to_container(
        file.path().to_str().unwrap(),
        "c:/usr/local/bin/wrq",
        "/usr/local/bin/wrq",
    )
    .unwrap();
    let mut archive = tar::Archive::new(bytes.as_slice());
    let mut entry = archive.entries().unwrap().next().unwrap().unwrap();
    assert!(entry.header().entry_type().is_file());
    let mut uploaded = Vec::new();
    entry.read_to_end(&mut uploaded).unwrap();
    assert_eq!(uploaded, std::fs::read(file.path()).unwrap());
}

#[test]
fn engine_cp_from_container_unpacks_into_existing_dir_and_propagates_timeout() {
    use crate::docker::{command, words};
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c-cp", "alpine:3.20"])
            .code,
        0
    );
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let src_file = dir.path().join("hello.txt");
    std::fs::write(&src_file, b"hello").unwrap();
    assert_eq!(
        fake.docker(&["cp", src_file.to_str().unwrap(), "c-cp:/app/hello.txt"])
            .code,
        0
    );
    let dst_dir = dir.path().join("existing-dir");
    std::fs::create_dir_all(&dst_dir).unwrap();
    command(&words(&[
        "cp",
        "c-cp:/app/hello.txt",
        dst_dir.to_str().unwrap(),
    ]))
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dst_dir.join("hello.txt")).unwrap(),
        "hello"
    );

    fake.on_call(|_engine, op| {
        if op.starts_with("cp ") {
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "copy timed out",
            )));
        }
        None
    });
    let err = command(&words(&[
        "cp",
        "c-cp:/app/hello.txt",
        dst_dir.to_str().unwrap(),
    ]))
    .unwrap_err();
    fake.clear_hook();
    assert!(matches!(
        err,
        crate::Error::Io(ref io_err) if io_err.kind() == std::io::ErrorKind::TimedOut
    ));
}

#[test]
fn local_remove_covers_engine_error_and_cli_fallback() {
    use crate::docker::{Docker, Local};
    use std::os::unix::fs::PermissionsExt;

    let fake = crate::MockEngine::install();
    fake.on_call(|_engine, op| {
        if op.starts_with("remove_container ") {
            return Some(Err(std::io::Error::other("rm failed")));
        }
        None
    });
    assert!(Local.remove("container", "c-err").is_err());
    fake.clear_hook();
    drop(fake);

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let docker = dir.path().join("docker");
    std::fs::write(
        &docker,
        "#!/bin/sh\necho 'Error response from daemon: No such container: c-miss' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let prior = std::env::var_os("PATH").unwrap_or_default();
    std::env::set_var(
        "PATH",
        std::env::join_paths(
            std::iter::once(dir.path().to_path_buf()).chain(std::env::split_paths(&prior)),
        )
        .unwrap(),
    );
    Local.remove("container", "c-miss").unwrap();
}

#[test]
fn cancellable_read_checks_stop_flag_and_runs_command() {
    use std::process::Command;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    let err = crate::docker::cancellable_read(
        &mut Command::new("true"),
        Duration::from_secs(2),
        &AtomicBool::new(true),
    )
    .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);

    let out = crate::docker::cancellable_read(
        &mut Command::new("true"),
        Duration::from_secs(2),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(out.status.success());
}

#[test]
fn parse_image_summary_container_image_id_and_tar_slip_guard() {
    // Docker GET /images/json ImageSummary format (top-level Labels, integer Created)
    let summary = r#"[{"Id":"sha256:1","Size":42,"Created":1700000000,"RepoTags":["app:1","<none>:<none>"],"Labels":{"k":"v"}}]"#;
    let parsed = crate::docker::parse_image_inspection(summary).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].labels.get("k").map(String::as_str), Some("v"));
    assert_eq!(parsed[0].repo_tags, vec!["app:1"]);
    assert!(parsed[0].created.as_deref().unwrap().starts_with("2023-"));

    // Docker GET /containers/json ContainerSummary format with ImageID + tag
    let lines = [r#"{"Image":"app:1","ImageID":"sha256:1"}"#];
    let used = crate::docker::container_image_references(lines.into_iter(), |names| {
        assert_eq!(names, &["app:1"]);
        Ok(vec!["sha256:resolved".into()])
    })
    .unwrap();
    assert!(used.contains("sha256:1"));
    assert!(used.contains("sha256:resolved"));

    // validate_tar_rel_path rejects path traversal and absolute paths
    assert!(crate::docker::validate_tar_rel_path(std::path::Path::new("sub/ok.txt")).is_ok());
    let err =
        crate::docker::validate_tar_rel_path(std::path::Path::new("../escape.txt")).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(crate::docker::validate_tar_rel_path(std::path::Path::new("/abs/escape")).is_err());

    // unpack_dir_tar resolves hardlinks inside dst_path (not CWD)
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        let mut file_hdr = tar::Header::new_gnu();
        file_hdr.set_size(4);
        file_hdr.set_mode(0o644);
        file_hdr.set_cksum();
        builder
            .append_data(&mut file_hdr, "root/a.txt", &b"data"[..])
            .unwrap();
        let mut link_hdr = tar::Header::new_gnu();
        link_hdr.set_entry_type(tar::EntryType::Link);
        link_hdr.set_size(0);
        link_hdr.set_mode(0o644);
        builder
            .append_link(&mut link_hdr, "root/b.txt", "root/a.txt")
            .unwrap();
        builder.finish().unwrap();
    }
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let dst = dir.path().join("unpacked");
    crate::docker::unpack_dir_tar(tar_bytes, &dst, "c:/root", "unpacked").unwrap();
    assert_eq!(std::fs::read_to_string(dst.join("b.txt")).unwrap(), "data");

    // Non-normal leading path and empty stripped hardlink target are rejected.
    assert!(crate::docker::strip_leading_normal(std::path::Path::new("/abs/a")).is_err());
    assert!(crate::docker::strip_leading_normal(std::path::Path::new("../a")).is_err());
    let mut bad_link_tar = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut bad_link_tar);
        let mut link_hdr = tar::Header::new_gnu();
        link_hdr.set_entry_type(tar::EntryType::Link);
        link_hdr.set_size(0);
        link_hdr.set_mode(0o644);
        builder
            .append_link(&mut link_hdr, "root/b.txt", "only_one")
            .unwrap();
        builder.finish().unwrap();
    }
    assert!(crate::docker::unpack_dir_tar(bad_link_tar, &dst, "c:/root", "unpacked").is_err());
}
