#![allow(clippy::unwrap_used, reason = "test fixture failures should panic")]

use super::*;
use std::{sync::mpsc, thread, time::SystemTime};

#[test]
fn alias_publication_rejects_a_reserved_source_or_destination() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let alias = Alias {
        reference: "fixture:current".into(),
        project: "fixture".into(),
        image: "fixture:new".into(),
        instance: "fixture".into(),
        lock_path: root.path().join("alias.lock"),
        claims: crate::Claims::new(root.path(), "fixture"),
    };
    let labels: BTreeMap<_, _> = [
        ("wrq.managed".into(), "true".into()),
        ("wrq.alias.project".into(), "fixture".into()),
    ]
    .into();
    for tag in [&alias.image, &alias.reference] {
        fake.image_with_labels(tag, root.path(), labels.clone());
        let id = crate::docker::inspect_images(std::slice::from_ref(tag))
            .unwrap()
            .pop()
            .unwrap()
            .id;
        alias
            .claims
            .sweep_unclaimed(&id, || {
                let err = alias.move_if_owned().unwrap_err();
                assert!(err.to_string().contains("unsettled sweep removal"));
                Ok(())
            })
            .unwrap();
    }
    alias.move_if_owned().unwrap();
    assert_eq!(fake.docker(&["image", "rm", &alias.reference]).code, 0);
    assert_eq!(fake.docker(&["image", "rm", &alias.image]).code, 0);
    assert!(alias
        .move_if_owned()
        .unwrap_err()
        .to_string()
        .contains("source fixture:new is unavailable"));
}

#[test]
fn stop_image_build_refuses_a_gap_between_run_steps() {
    let (stop, outcome) = fake_stopped_generation(
        "echo next-step-ran; test -z \"$iid\" || printf 'sha256:%064d' 1 > \"$iid\"; exit 0",
        Some(false),
    );
    assert!(stop.unwrap_err().to_string().contains("stop not confirmed"));
    outcome.unwrap();
}

#[test]
fn stop_image_build_keeps_slice_on_clean_eof_without_image_id() {
    for finish in ["exit 0", "printf 'not-an-image-id' > \"$iid\"; exit 0"] {
        let (stop, outcome) = fake_stopped_generation(finish, None);
        assert!(stop.unwrap_err().to_string().contains("stop not confirmed"));
        assert!(outcome
            .unwrap_err()
            .message
            .contains("no verified image ID"));
    }
}

#[test]
fn stop_image_build_requires_a_terminal_engine_rejection() {
    for (drop_ok, cleanup) in [
        (false, "slice removal not confirmed"),
        (true, "slice removal confirmed"),
    ] {
        let (stop, outcome) = fake_stopped_generation(
            "echo 'building at STEP \"RUN sleep 75\": exit status 1' >&2; exit 1",
            Some(drop_ok),
        );
        let report = stop.unwrap();
        assert!(report.contains("helper accepted cgroup.kill"), "{report}");
        assert!(report.contains("verified empty"));
        assert!(report.contains("same-generation terminal engine rejection"));
        assert!(report.contains(cleanup));
        assert!(report.contains("no images or logs removed"));
        assert!(outcome
            .unwrap_err()
            .tail
            .iter()
            .any(|line| line.starts_with("building at STEP")));
    }
}

#[test]
fn stop_image_build_does_not_treat_stdout_or_client_loss_as_rejection() {
    let (stop, outcome) = fake_stopped_generation(
        "echo 'building at STEP \"RUN sleep 75\": exit status 1'; echo 'unexpected EOF' >&2; exit 1",
        None,
    );
    assert!(stop.unwrap_err().to_string().contains("stop not confirmed"));
    assert!(outcome
        .unwrap_err()
        .tail
        .iter()
        .any(|line| line == "unexpected EOF"));
}

fn fake_stopped_generation(
    finish: &str,
    cleanup: Option<bool>,
) -> (Result<String>, std::result::Result<(), BuildFailure>) {
    use std::os::unix::net::UnixListener;
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let tree = tempfile::tempdir_in("../../tmp").unwrap();
    let socket = root.path().join("quota.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let builds = Builds::new(root.path(), "test", 8192).with_build_helper(socket);
    let mut inputs = BuildInputs {
        key: "a".repeat(64),
        base: None,
        alias_project: None,
        tree: tree.path().into(),
        context: PathBuf::new(),
        dockerfile: "Dockerfile".into(),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    inputs.set_use_source("fixture-project", "prepared-job");
    let base = "rust-ci:1";
    fake.image(base, tree.path());
    let base_id = crate::docker::inspect_images(&[base.into()]).unwrap()[0]
        .id
        .clone();
    fs::write(
        tree.path().join("Dockerfile"),
        "ARG VERSION=1\nFROM rust-ci:${VERSION}\n",
    )
    .unwrap();
    let release = root.path().join("release");
    let seen_args = Arc::new(Mutex::new(String::new()));
    let seen_args_hook = Arc::clone(&seen_args);
    let release_hook = release.clone();
    let finish = finish.to_owned();
    fake.on_build(move |_engine, args| {
        let joined = args.join(" ");
        *seen_args_hook.lock().unwrap() = joined.clone();
        let iid = args
            .windows(2)
            .find(|w| w[0] == "--iidfile")
            .map(|w| w[1].clone())
            .unwrap_or_default();
        for _ in 0..200 {
            if release_hook.exists() {
                let script = format!("printf '%s\\n' \"$ARGS\"; {finish}");
                let output = Command::new("sh")
                    .args(["-c", &script])
                    .env("ARGS", &joined)
                    .env("iid", &iid)
                    .output();
                return Some(output);
            }
            crate::clock::sleep_blocking(Duration::from_millis(10));
        }
        Some(Command::new("sh").args(["-c", "exit 2"]).output())
    });
    let exchange = |reply: &dyn Fn(&str, &str) -> (&'static str, String)| {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut req_line = String::new();
        reader.read_line(&mut req_line).unwrap();
        let mut content_len = 0_usize;
        loop {
            let mut hdr = String::new();
            reader.read_line(&mut hdr).unwrap();
            if hdr == "\r\n" || hdr.is_empty() {
                break;
            }
            if let Some((name, val)) = hdr.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    content_len = val.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut req_body = vec![0_u8; content_len];
        if content_len > 0 {
            std::io::Read::read_exact(&mut reader, &mut req_body).unwrap();
        }
        let body_str = String::from_utf8_lossy(&req_body).into_owned();
        let (status, resp_body) = reply(req_line.trim_end(), &body_str);
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
            resp_body.len()
        );
        stream.write_all(resp.as_bytes()).unwrap();
        (req_line, body_str)
    };
    let build = builds
        .request_for("prepared-launch-7", &inputs, &BuildQuota::default())
        .unwrap();
    let (_, create_body) = exchange(&|req_line, _body| {
        assert!(req_line.starts_with("POST /v5.0.0/libpod/pods/create "));
        assert!(
            !build.progress().process_running,
            "preparing the build cgroup"
        );
        ("201 Created", r#"{"Id":"pod-1"}"#.into())
    });
    let unit = serde_json::from_str::<serde_json::Value>(&create_body).unwrap()["name"]
        .as_str()
        .unwrap()
        .to_owned();
    let expected_parent = format!("/user.slice/{unit}.slice");
    let (inspect_line, _) = exchange(&|req_line, _| {
        assert!(req_line.starts_with(&format!("GET /v5.0.0/libpod/pods/{unit}/json ")));
        ("200 OK", format!(r#"{{"CgroupPath":"{expected_parent}"}}"#))
    });
    assert!(inspect_line.contains(&unit));
    wait_for(|| {
        seen_args
            .lock()
            .unwrap()
            .contains(&format!("--cgroup-parent {expected_parent}"))
    });
    assert!(builds
        .stop(&"b".repeat(64))
        .unwrap_err()
        .to_string()
        .contains("no active"));
    assert!(builds
        .stop("../wrong")
        .unwrap_err()
        .to_string()
        .contains("invalid"));
    assert!(builds
        .active_report()
        .starts_with(&format!("{} idle ", inputs.key())));
    let stop = thread::scope(|scope| {
        let refused = scope.spawn(|| builds.stop(inputs.key()).unwrap_err());
        let (attempted, _) = exchange(&|_, _| {
            assert!(matches!(
                builds.readiness(&inputs).unwrap(),
                BuildReadiness::Building(progress) if progress.process_running
            ));
            ("500 Internal Server Error", "kill failed".into())
        });
        assert!(attempted.starts_with(&format!("POST /v5.0.0/libpod/pods/{unit}/kill ")));
        assert!(refused
            .join()
            .unwrap()
            .to_string()
            .contains("stop not confirmed"));
        assert!(build.result().is_none());
        let stop = scope.spawn(|| builds.stop(inputs.key()));
        let (killed, _) = exchange(&|_, _| ("204 No Content", String::new()));
        assert!(killed.starts_with(&format!("POST /v5.0.0/libpod/pods/{unit}/kill ")));
        fs::write(release, "").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut dropped = false;
        wait_for(|| {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with(&format!("DELETE /v5.0.0/libpod/pods/{unit}?force=true ")));
                loop {
                    let mut hdr = String::new();
                    reader.read_line(&mut hdr).unwrap();
                    if hdr == "\r\n" || hdr.is_empty() {
                        break;
                    }
                }
                let (status, body) = if cleanup == Some(true) {
                    ("204 No Content", "")
                } else {
                    ("500 Internal Server Error", "busy")
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
                dropped = true;
            }
            build.result().is_some()
        });
        assert_eq!(dropped, cleanup.is_some(), "asked to drop slice");
        stop.join().unwrap()
    });
    assert_eq!(builds.active_report(), "no active image builds");
    assert_eq!(
        build.settlement_confirmed(),
        cleanup.is_some(),
        "engine settlement"
    );
    assert_eq!(
        lock(&build.control().state).group.is_some(),
        cleanup.is_none()
    );
    assert!(builds
        .stop(inputs.key())
        .unwrap_err()
        .to_string()
        .contains("no active"));
    if let Ok(report) = &stop {
        assert!(report.contains(&unit));
    }
    let outcome = build.result().unwrap();
    assert_prepared_uses(
        root.path(),
        base,
        &base_id,
        &inputs,
        lock(&build.0).generation,
        outcome.is_ok(),
    );
    assert_eq!(fake.docker(&["image", "rm", base]).code, 0);
    (stop, outcome)
}

fn assert_prepared_uses(
    root: &Path,
    base: &str,
    base_id: &str,
    inputs: &BuildInputs,
    generation: u64,
    succeeded: bool,
) {
    let db = rusqlite::Connection::open(root.join("image-uses.sqlite")).unwrap();
    let observed: String = db.query_row("SELECT image_id FROM image_uses WHERE project='fixture-project' AND job='prepared-job' AND tag=?1 AND role='base' AND attempt IS NULL AND build_key=?2 AND build_generation=?3", [base, inputs.key(), &generation.to_string()], |row| row.get(0)).unwrap();
    assert_eq!(observed, base_id);
    if succeeded {
        let row: (String, String) = db.query_row("SELECT image_id,tag FROM image_uses WHERE project='fixture-project' AND job='prepared-job' AND role='built' AND attempt IS NULL AND build_key=?1 AND build_generation=?2", [inputs.key(), &generation.to_string()], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!(row, (format!("sha256:{:064}", 1), inputs.image("test")));
    } else {
        let built: u32 = db
            .query_row(
                "SELECT count(*) FROM image_uses WHERE role='built'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            built, 0,
            "a build without a receipt must not record a result"
        );
    }
}

#[test]
fn image_build_uses_container_socket_without_host_helper() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let socket = root.path().join("engine.sock");
    fs::write(&socket, b"").unwrap();
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let open = || {
        crate::Runner::open(root.path().join("attempts"), crate::RunnerConfig::default()).unwrap()
    };
    assert!(open().builds.build_helper.is_none());
    std::env::set_var("WRQ_CONTAINER_SOCKET", &socket);
    assert_eq!(
        open().builds.build_helper.as_deref(),
        Some(socket.as_path())
    );
    std::env::remove_var("WRQ_CONTAINER_SOCKET");
}

#[test]
fn non_podman_or_invalid_cgroup_does_not_confuse_containment_with_success() {
    use std::os::unix::net::UnixListener;
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let source = tempfile::tempdir_in("../../tmp").unwrap();
    let socket = root.path().join("engine.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let builds = Builds::new(root.path(), "test", 512).with_build_helper(socket);
    let mut inputs = BuildInputs {
        key: "a".repeat(64),
        base: None,
        alias_project: None,
        tree: source.path().into(),
        context: PathBuf::new(),
        dockerfile: "Dockerfile".into(),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    fs::write(
        source.path().join("Dockerfile"),
        "FROM scratch\nRUN false\n",
    )
    .unwrap();
    let reply_http = |status: &str, body: &str| {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut len = 0_usize;
        loop {
            let mut hdr = String::new();
            reader.read_line(&mut hdr).unwrap();
            if hdr == "\r\n" || hdr.is_empty() {
                break;
            }
            if let Some((n, v)) = hdr.split_once(':') {
                if n.eq_ignore_ascii_case("content-length") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
        }
        if len > 0 {
            let mut sink = vec![0_u8; len];
            std::io::Read::read_exact(&mut reader, &mut sink).unwrap();
        }
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(resp.as_bytes()).unwrap();
        line
    };

    // Case 1: Docker Engine returns 404 on /libpod/pods/create -> runs without cgroup parent.
    let build = builds.request(&inputs, &BuildQuota::default()).unwrap();
    assert!(builds
        .stop(inputs.key())
        .unwrap_err()
        .to_string()
        .contains("no verified build cgroup"));
    assert!(
        reply_http("404 Not Found", "not found").starts_with("POST /v5.0.0/libpod/pods/create ")
    );
    wait_for(|| build.result().is_some());
    assert!(build
        .result()
        .unwrap()
        .unwrap_err()
        .message
        .contains("RUN false failed"));

    // Case 2: Invalid cgroup path -> build rejected and pod cleaned up.
    inputs.key = "b".repeat(64);
    let build = builds.request(&inputs, &BuildQuota::default()).unwrap();
    assert!(reply_http("201 Created", r#"{"Id":"pod-1"}"#)
        .starts_with("POST /v5.0.0/libpod/pods/create "));
    assert!(reply_http("200 OK", r#"{"CgroupPath":"/../escape"}"#)
        .starts_with("GET /v5.0.0/libpod/pods/wrqbuild"));
    assert!(reply_http("204 No Content", "").starts_with("DELETE /v5.0.0/libpod/pods/wrqbuild"));
    wait_for(|| build.result().is_some());
    assert!(build
        .result()
        .unwrap()
        .unwrap_err()
        .message
        .contains("did not return a valid cgroup"));

    let calls = fake.calls();
    let actual: Vec<_> = calls
        .iter()
        .filter(|call| call.starts_with("build "))
        .collect();
    assert_eq!(actual.len(), 1);
    assert!(!actual[0].contains("--cgroup-parent"));
}

#[test]
fn preparation_docker_timeout_retries_image_inspect() {
    preparation_image_timeout(false);
}

#[test]
fn preparation_docker_timeout_names_image_inspect_after_two_calls() {
    preparation_image_timeout(true);
}

fn preparation_image_timeout(twice: bool) {
    use crate::bounded_tests::assert_docker_retry;
    use std::io::Write as _;
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    let inputs = BuildInputs {
        key: "a".repeat(64),
        base: Some(("checker".into(), "version".into())),
        alias_project: None,
        tree: root.path().into(),
        context: PathBuf::new(),
        dockerfile: "Dockerfile".into(),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    let image = inputs.image("test");
    fake.image(&image, root.path());
    let expected_op = format!("inspect_image {image}");
    let remaining =
        std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(usize::from(twice) + 1));
    let calls_path = root.path().join("calls");
    fake.on_call(move |_engine, op| {
        if op == expected_op {
            let left = remaining.load(std::sync::atomic::Ordering::SeqCst);
            if left > 0 {
                remaining.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                let mut f = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&calls_path)
                    .unwrap();
                let _ = writeln!(f, "delayed");
                return Some(Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "still running after 300ms",
                )));
            }
            let mut f = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&calls_path)
                .unwrap();
            let _ = writeln!(f, "completed");
        }
        None
    });
    let result = builds.prepare_base("job-id", "job", &inputs, &BuildQuota::default());
    fake.clear_hook();
    assert_eq!(fake.docker(&["image", "rm", &image]).code, 0);

    if twice {
        assert_eq!(
            result.unwrap_err().to_string(),
            "docker image inspect: still running after 300ms"
        );
    } else {
        assert_eq!(result.unwrap().image, image);
    }
    assert_docker_retry(root.path(), "job-id", twice);
}

#[test]
fn repeated_initial_named_image_request_keeps_original_failure_after_log_eviction() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    let source = tempfile::tempdir().unwrap();
    let inputs = BuildInputs {
        key: "a".repeat(64),
        base: Some(("checker".into(), "version".into())),
        alias_project: None,
        tree: source.path().into(),
        context: PathBuf::new(),
        dockerfile: "Dockerfile".into(),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    let recipe = source.path().join("Dockerfile");
    fs::write(&recipe, "FROM alpine:3.20\nRUN false\n").unwrap();
    let quota = BuildQuota::default();
    let _lost_reply = builds.prepare_base("old", "job", &inputs, &quota).unwrap();
    let first = lock(&builds.registry).entries[inputs.key()].clone();
    wait_for(|| first.result().is_some());
    let original = first.result().unwrap().unwrap_err();
    assert_eq!(
        original.tail,
        ["Error response from daemon: RUN false failed"]
    );
    drop(first);
    builds
        .expire(Duration::MAX, 1, || Ok(0), |_| Ok(true))
        .unwrap();
    assert!(!builds.directory.join(inputs.key()).exists());
    let replay = builds.prepare_base("old", "job", &inputs, &quota).unwrap();
    assert_eq!(
        builds
            .prepared_readiness(inputs.key(), Some(&replay))
            .unwrap(),
        BuildReadiness::Failed(original.clone())
    );
    fs::write(&recipe, "FROM alpine:3.20\n").unwrap();
    let next = builds.prepare_base("new", "job", &inputs, &quota).unwrap();
    let second = lock(&builds.registry).entries[inputs.key()].clone();
    wait_for_build(&second);
    let repeated = builds.prepare_base("old", "job", &inputs, &quota).unwrap();
    assert_eq!(
        builds
            .prepared_readiness(inputs.key(), Some(&repeated))
            .unwrap(),
        BuildReadiness::Failed(original)
    );
    assert_eq!(
        builds
            .prepared_readiness(inputs.key(), Some(&next))
            .unwrap(),
        BuildReadiness::Present
    );
    builds
        .expire(Duration::ZERO, 0, || Ok(0), |_| Ok(true))
        .unwrap();
    let aged = builds.prepare_base("old", "job", &inputs, &quota).unwrap();
    assert_eq!(
        builds
            .prepared_readiness(inputs.key(), Some(&aged))
            .unwrap(),
        BuildReadiness::Present
    );
    assert_eq!(fake.docker(&["image", "rm", &inputs.image("test")]).code, 0);
}

#[test]
fn named_prepared_reply_does_not_join_another_build_after_restart() {
    let _fake = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let inputs = BuildInputs {
        key: "a".repeat(64),
        base: Some(("checker".into(), "version".into())),
        alias_project: None,
        tree: source.path().into(),
        context: PathBuf::new(),
        dockerfile: "Dockerfile".into(),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    fs::write(
        source.path().join("Dockerfile"),
        "FROM alpine:3.20\nRUN false\n",
    )
    .unwrap();
    let builds = Builds::new(root.path(), "same-runner", 4096);
    let quota = BuildQuota::default();
    let old = builds.prepare_base("old", "job", &inputs, &quota).unwrap();
    let first = lock(&builds.registry).entries[inputs.key()].clone();
    wait_for(|| first.result().is_some());
    drop(builds);
    let restarted = Builds::new(root.path(), "same-runner", 4096);
    let new = restarted
        .prepare_base("new", "job", &inputs, &quota)
        .unwrap();
    let second = lock(&restarted.registry).entries[inputs.key()].clone();
    wait_for(|| second.result().is_some());
    assert_ne!(old.generation, new.generation);
    assert_eq!(
        restarted
            .prepared_readiness(inputs.key(), Some(&old))
            .unwrap(),
        BuildReadiness::Absent
    );
    assert!(restarted
        .records(inputs.key(), Some(&old), &BTreeMap::new())
        .unwrap()
        .is_none());
}

#[test]
fn named_retry_does_not_replace_the_joined_build_records() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 4096);
    let source = tempfile::tempdir().unwrap();
    let inputs = BuildInputs {
        key: "a".repeat(64),
        base: Some(("checker".into(), "version".into())),
        alias_project: None,
        tree: source.path().into(),
        context: PathBuf::new(),
        dockerfile: "Dockerfile".into(),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    let recipe = source.path().join("Dockerfile");
    let quota = BuildQuota::default();
    fs::write(&recipe, "FROM alpine:3.20\nRUN false\n").unwrap();
    let old = builds.prepare_base("old", "job", &inputs, &quota).unwrap();
    let first = lock(&builds.registry).entries[inputs.key()].clone();
    wait_for(|| first.result().is_some());
    assert!(builds
        .records(inputs.key(), Some(&old), &BTreeMap::new())
        .unwrap()
        .is_some());
    fs::write(&recipe, "FROM alpine:3.20\n").unwrap();
    builds.prepare_base("new", "job", &inputs, &quota).unwrap();
    let next = lock(&builds.registry).entries[inputs.key()].clone();
    wait_for_build(&next);
    let (_, records) = builds
        .records(inputs.key(), Some(&old), &BTreeMap::new())
        .unwrap()
        .unwrap();
    let failure = first.result().unwrap().unwrap_err();
    assert_eq!(
        records
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>(),
        failure.tail
    );
    assert_eq!(
        builds.prepared_readiness(inputs.key(), Some(&old)).unwrap(),
        BuildReadiness::Failed(failure)
    );
    assert_eq!(fake.docker(&["image", "rm", &inputs.image("test")]).code, 0);
}

#[test]
fn blocked_shared_image_eviction_does_not_stall_another_key() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    let source = tempfile::tempdir().unwrap();
    let dockerfile = source.path().join("Dockerfile");
    fs::write(&dockerfile, "FROM alpine:3.20\n").unwrap();
    let old = "a".repeat(64);
    let inputs = |key| BuildInputs {
        base: None,
        alias_project: None,
        key,
        tree: source.path().into(),
        context: source.path().into(),
        dockerfile: dockerfile.clone(),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    let previous = builds
        .request(&inputs(old.clone()), &BuildQuota::default())
        .unwrap();
    let inputs = inputs("b".repeat(64));
    wait_for_build(&previous);

    let blocked = root.path().join("blocked");
    let release = root.path().join("release");
    let blocked_hook = blocked.clone();
    let release_hook = release.clone();
    fake.on_call(move |_engine, op| {
        if op.starts_with("delete_image ") {
            let _ = fs::write(&blocked_hook, "");
            while !release_hook.exists() {
                crate::clock::sleep_blocking(Duration::from_millis(10));
            }
        }
        None
    });

    thread::scope(|scope| {
        let expiry = scope.spawn(|| {
            builds
                .expire(
                    Duration::ZERO,
                    0,
                    || Ok(0),
                    |key| builds.evict_image(key, &Default::default(), &[]),
                )
                .unwrap();
        });
        let (send, receive) = mpsc::channel();
        let blocked = &blocked;
        let builds = &builds;
        let inputs = &inputs;
        scope.spawn(move || {
            wait_for(|| blocked.exists());
            assert_eq!(builds.readiness(inputs).unwrap(), BuildReadiness::Absent);
            let build = builds.request(inputs, &BuildQuota::default()).unwrap();
            wait_for_build(&build);
            send.send(builds.readiness(inputs).unwrap()).unwrap();
        });
        let ready = receive.recv_timeout(Duration::from_secs(2));
        fs::write(&release, "").unwrap();
        expiry.join().unwrap();
        assert_eq!(
            ready.expect("another key must finish while image rm is blocked"),
            BuildReadiness::Present
        );
    });
    assert_eq!(builds.key_readiness(&old).unwrap(), BuildReadiness::Absent);
    assert!(!builds.directory.join(old).exists());
    assert!(builds
        .evict_image(inputs.key(), &Default::default(), &[])
        .unwrap());
}

#[test]
fn same_key_request_rechecks_cached_success_after_eviction() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    let source = tempfile::tempdir().unwrap();
    let inputs = BuildInputs {
        base: None,
        alias_project: None,
        key: "a".repeat(64),
        tree: source.path().into(),
        context: source.path().into(),
        dockerfile: source.path().join("Dockerfile"),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    fs::write(&inputs.dockerfile, "FROM alpine:3.20\n").unwrap();
    let quota = BuildQuota::default();
    let previous = builds.request(&inputs, &quota).unwrap();
    wait_for_build(&previous);

    let inspected = root.path().join("inspected");
    let release = root.path().join("release");
    let inspected_hook = inspected.clone();
    let release_hook = release.clone();
    fake.on_call(move |_engine, op| {
        if op.starts_with("inspect_image ") && !inspected_hook.exists() {
            let _ = fs::write(&inspected_hook, "");
            while !release_hook.exists() {
                crate::clock::sleep_blocking(Duration::from_millis(10));
            }
        }
        None
    });

    let rebuilt = thread::scope(|scope| {
        let request = scope.spawn(|| builds.request(&inputs, &quota).unwrap());
        wait_for(|| inspected.exists());
        let eviction = builds.expire(
            Duration::ZERO,
            0,
            || Ok(0),
            |key| builds.evict_image(key, &Default::default(), &[]),
        );
        let retired = !builds.directory.join(inputs.key()).exists();
        fs::write(&release, "").unwrap();
        eviction.unwrap();
        assert!(
            retired,
            "eviction must retire the old build before inspect returns"
        );
        request.join().unwrap()
    });
    assert!(
        !Arc::ptr_eq(&rebuilt.0, &previous.0),
        "request returned stale build success"
    );
    wait_for_build(&rebuilt);
    assert_eq!(builds.readiness(&inputs).unwrap(), BuildReadiness::Present);
    assert!(builds
        .evict_image(inputs.key(), &Default::default(), &[])
        .unwrap());
}

#[test]
fn image_build_records_resume_across_compaction() {
    use std::io::Cursor;
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    fs::create_dir(&builds.directory).unwrap();
    let key = "a".repeat(64);
    let path = builds.directory.join(&key);
    fs::write(&path, "wrq-build test-generation\n").unwrap();
    let now = Instant::now();
    let build = Build(Arc::new(Mutex::new(State {
        generation: 0,
        control: Arc::default(),
        started: now,
        output: now,
        ended: None,
        log_ready: true,
        process_running: false,
        settled: true,
        warning: None,
        result: Ok(()),
    })));
    let input = (1..=200).map(|n| format!("line-{n}\n")).collect::<String>();
    retain(
        Cursor::new(input),
        &build,
        &path,
        512,
        &mut VecDeque::new(),
        0,
    )
    .unwrap();
    let (identity, all) = builds
        .records(&key, None, &BTreeMap::new())
        .unwrap()
        .unwrap();
    assert_eq!(all[0].sequence, 1);
    assert!(builds
        .records(&key, None, &BTreeMap::from([(String::new(), 0)]))
        .unwrap()
        .is_none());
    let (_, replay) = builds
        .records(&key, None, &BTreeMap::from([(identity, 20)]))
        .unwrap()
        .unwrap();
    assert_eq!(replay[0].stream, crate::Stream::Marker);
    assert_eq!(replay.last().unwrap().sequence, 200);
    assert!(replay
        .windows(2)
        .all(|pair| pair[0].sequence + 1 == pair[1].sequence));
    assert!(fs::metadata(path).unwrap().len() <= 512);
}

fn wait_for_build(build: &Build) {
    wait_for(|| build.result().is_some());
    assert_eq!(build.result(), Some(Ok(())));
}

fn wait_for(mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "fixture did not advance"
        );
        crate::clock::sleep_blocking(Duration::from_millis(10));
    }
}

#[test]
fn another_runner_cannot_prepare_an_image_only_its_builder_can_protect() {
    let fake = crate::MockEngine::install();
    let source = tempfile::tempdir().unwrap();
    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    fs::write(source.path().join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
    let input = BuildInputs {
        key: "a".repeat(64),
        base: None,
        alias_project: None,
        tree: source.path().into(),
        context: PathBuf::new(),
        dockerfile: "Dockerfile".into(),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    let a = Builds::new(root_a.path(), "runner-a", 512);
    let b = Builds::new(root_b.path(), "runner-b", 512);
    let legacy = format!("localhost/wrq-build:{}", input.key());
    assert_eq!(
        fake.docker(&[
            "build",
            "--label",
            "wrq.image.runner=runner-a",
            "--label",
            "wrq.component=job",
            "--tag",
            &legacy,
            "--file",
            source.path().join("Dockerfile").to_str().unwrap(),
            "--",
            source.path().to_str().unwrap()
        ])
        .code,
        0
    );
    assert_eq!(a.readiness(&input).unwrap(), BuildReadiness::Absent);
    wait_for_build(&a.request(&input, &BuildQuota::default()).unwrap());
    assert_eq!(b.readiness(&input).unwrap(), BuildReadiness::Absent);
    wait_for_build(&b.request(&input, &BuildQuota::default()).unwrap());
    let configured = [crate::image_build::shared_image("runner-a", input.key())];
    assert!(!a
        .evict_image(input.key(), &Default::default(), &configured)
        .unwrap());
    assert!(a
        .evict_image(input.key(), &Default::default(), &[])
        .unwrap());
    assert!(!input.image_exists("runner-a").unwrap());
    assert_eq!(b.readiness(&input).unwrap(), BuildReadiness::Present);
    assert!(BuildInputs::inspect_image(&legacy, None).unwrap());
    assert_eq!(fake.docker(&["image", "rm", &legacy]).code, 0);
    assert_eq!(
        fake.docker(&["image", "rm", &input.image("runner-b")]).code,
        0
    );
}

#[test]
fn shared_image_expiry_skips_protected_and_foreign_images() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    let dockerfile = root.path().join("Dockerfile");
    fs::write(&dockerfile, "FROM alpine:3.20\n").unwrap();
    fs::create_dir(&builds.directory).unwrap();
    let key = "a".repeat(64);
    let foreign = "b".repeat(64);
    let tag = |key: &str| shared_image("test", key);
    for (key, owner) in [(&key, "test"), (&foreign, "someone-else")] {
        assert_eq!(
            fake.docker(&[
                "build",
                "--file",
                dockerfile.to_str().unwrap(),
                "--tag",
                &tag(key),
                "--label",
                &format!("wrq.image.runner={owner}"),
                "--label",
                "wrq.component=job",
                "--",
                root.path().to_str().unwrap()
            ])
            .code,
            0
        );
        fs::write(builds.directory.join(key), "build log").unwrap();
    }
    for protected in [
        std::collections::BTreeSet::from([key.clone()]),
        Default::default(),
    ] {
        builds
            .expire(
                Duration::MAX,
                1,
                || Ok(0),
                |key| builds.evict_image(key, &protected, &[]),
            )
            .unwrap();
        assert_eq!(
            builds.directory.join(&key).exists(),
            protected.contains(&key)
        );
        assert_eq!(
            BuildInputs::inspect_image(&tag(&key), None).unwrap(),
            protected.contains(&key)
        );
        assert!(BuildInputs::inspect_image(&tag(&foreign), None).unwrap());
    }
    assert!(builds.evict_image(&key, &Default::default(), &[]).unwrap());
    assert_eq!(fake.docker(&["image", "rm", &tag(&foreign)]).code, 0);
}

#[test]
fn image_build_eviction_error_keeps_the_log_for_retry() {
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    fs::create_dir(&builds.directory).unwrap();
    let key = "a".repeat(64);
    let log = builds.directory.join(&key);
    fs::write(&log, "build log").unwrap();
    builds
        .expire(
            Duration::ZERO,
            0,
            || Ok(u64::MAX),
            |key| {
                assert_eq!(key, "a".repeat(64));
                Err(Error::Invalid("claim store unreadable".into()))
            },
        )
        .unwrap();
    assert!(log.exists());
}

#[test]
fn image_build_disk_floor_evicts_only_the_oldest_finished_logs_and_results() {
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    fs::create_dir(&builds.directory).unwrap();
    let now = Instant::now();
    for (order, key) in ["live", "z-oldest", "m-middle", "a-newest"]
        .into_iter()
        .enumerate()
    {
        let log = fs::File::create(builds.directory.join(key)).unwrap();
        log.set_modified(
            SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(order).unwrap()),
        )
        .unwrap();
        let started = now - Duration::from_secs(4 - u64::try_from(order).unwrap());
        lock(&builds.registry).entries.insert(
            key.into(),
            Build(Arc::new(Mutex::new(State {
                generation: 0,
                control: Arc::default(),
                started,
                output: started,
                ended: (key != "live").then_some(started),
                log_ready: true,
                process_running: key == "live",
                settled: true,
                warning: None,
                result: Ok(()),
            }))),
        );
    }
    fs::write(builds.directory.join("live.new"), "partial compaction").unwrap();
    let mut samples = 0;
    builds
        .expire(
            Duration::MAX,
            1,
            || {
                drop(
                    builds
                        .registry
                        .try_lock()
                        .expect("disk probe must not hold registry lock"),
                );
                let exists = |key| builds.directory.join(key).exists();
                assert!(exists("live"));
                assert!(exists("live.new"));
                assert!(exists("a-newest"));
                assert_eq!(exists("z-oldest"), samples == 0);
                assert_eq!(exists("m-middle"), samples < 2);
                samples += 1;
                Ok(u64::from(samples == 3))
            },
            |_| Ok(true),
        )
        .unwrap();
    assert_eq!(samples, 3);
    assert!(builds.directory.join("live").exists());
    assert!(!builds.directory.join("z-oldest").exists());
    assert!(!builds.directory.join("m-middle").exists());
    assert!(builds.directory.join("a-newest").exists());
    let registry = lock(&builds.registry);
    assert_eq!(
        registry
            .entries
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["a-newest", "live"]
    );
    assert!(registry.entries["live"].result().is_none());
}

#[test]
fn image_build_expiry_skips_replacements_during_disk_probe() {
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    fs::create_dir(&builds.directory).unwrap();
    let build = |finished| {
        let started = Instant::now();
        Build(Arc::new(Mutex::new(State {
            generation: 0,
            control: Arc::default(),
            started,
            output: started,
            ended: if finished { Some(started) } else { None },
            log_ready: true,
            process_running: !finished,
            settled: true,
            warning: None,
            result: Ok(()),
        })))
    };
    for key in ["active", "completed", "unchanged"] {
        fs::write(builds.directory.join(key), "original").unwrap();
        lock(&builds.registry)
            .entries
            .insert(key.into(), build(true));
    }
    let vanished = builds.directory.join("vanished");
    fs::write(&vanished, "orphan").unwrap();
    let mut samples = 0;
    builds
        .expire(
            Duration::MAX,
            1,
            || {
                if samples == 0 {
                    fs::remove_file(&vanished).unwrap();
                    let mut registry = builds
                        .registry
                        .try_lock()
                        .expect("disk probe must not hold registry lock");
                    for (key, finished) in [("active", false), ("completed", true)] {
                        fs::write(builds.directory.join(key), "replacement").unwrap();
                        registry.entries.insert(key.into(), build(finished));
                    }
                }
                samples += 1;
                Ok(0)
            },
            |_| Ok(true),
        )
        .unwrap();
    assert_eq!(samples, 2);
    for key in ["active", "completed"] {
        assert_eq!(
            fs::read_to_string(builds.directory.join(key)).unwrap(),
            "replacement"
        );
    }
    assert!(!builds.directory.join("unchanged").exists());
    let registry = lock(&builds.registry);
    assert!(registry.entries["active"].result().is_none());
    registry.entries["completed"].result().unwrap().unwrap();
    assert!(!registry.entries.contains_key("unchanged"));
}
