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
