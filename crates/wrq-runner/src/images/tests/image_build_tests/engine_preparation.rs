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
