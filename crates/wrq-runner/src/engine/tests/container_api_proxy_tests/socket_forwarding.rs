fn dial(path: &Path) -> Client {
    let stream = Client::connect(path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
}

fn headers(reader: &mut impl BufRead) -> String {
    let mut result = String::new();
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            return result;
        }
        result.push_str(&line);
    }
}

fn discard_startup_probe(listener: &UnixListener) {
    // The proxy has already closed this connection. macOS rejects setting a timeout on it.
    drop(listener.accept().unwrap());
}

fn accept(listener: &UnixListener) -> BufReader<Client> {
    let (stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    BufReader::new(stream)
}

// r[verify ci.container-proxy]
#[test]
fn ci_socket_keeps_jobs_separate_and_forwards_requests() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let upstream = dir.path().join("engine");
    let listener = UnixListener::bind(&upstream).unwrap();
    let runner = Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let first = runner
        .start_container_api_proxy("ci-a", &upstream, &[2, 4])
        .unwrap()
        .join("docker.sock");
    let second = runner
        .start_container_api_proxy("ci-b", &upstream, &[6, 7])
        .unwrap()
        .join("docker.sock");
    discard_startup_probe(&listener);
    discard_startup_probe(&listener);
    let paths = [
        "POST /exec/id/start",
        "GET /containers/id/logs?follow=1",
        "POST /containers/id/start",
        "POST /containers/id/wait",
    ];
    let daemon = thread::spawn(move || {
        for ids in ["2,4", "6,7"] {
            let mut stream = accept(&listener);
            let h = headers(&mut stream);
            assert!(
                h.starts_with("POST /v1.40/containers/create?name=task HTTP/1.1"),
                "{h}"
            );
            let length: usize = h
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut buf = vec![0; length];
            stream.read_exact(&mut buf).unwrap();
            let body: Value = serde_json::from_slice(&buf).unwrap();
            assert_eq!(body["HostConfig"]["CpusetCpus"], ids);
            stream
                .get_mut()
                .write_all(
                    b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
        }
        for path in paths {
            let mut stream = accept(&listener);
            let h = headers(&mut stream);
            assert!(h.starts_with(path), "{h}");
            assert!(h.contains("x-sentinel: header\r\n"), "{h}");
            stream
                .get_mut()
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5242880\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            stream.get_mut().write_all(&[1]).unwrap();
            // The caller must see the first byte before the rest of the body exists.
            let mut ready = [0];
            stream.read_exact(&mut ready).unwrap();
            assert_eq!(ready, [7]);
            stream
                .get_mut()
                .write_all(&vec![2; 5 * 1024 * 1024 - 1])
                .unwrap();
        }
    });
    for socket in [&first, &second] {
        let mut stream = dial(socket);
        let body = r#"{"Image":"task"}"#;
        write!(stream, "POST /v1.40/containers/create?name=task HTTP/1.1\r\nHost: engine\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        assert!(headers(&mut BufReader::new(stream)).starts_with("HTTP/1.1 201"));
    }
    for path in paths {
        let mut stream = dial(&first);
        write!(stream, "{path} HTTP/1.1\r\nHost: engine\r\nX-Sentinel: header\r\nContent-Length: 1\r\nConnection: close\r\n\r\n").unwrap();
        let mut stream = BufReader::new(stream);
        assert!(headers(&mut stream).starts_with("HTTP/1.1 200"));
        let mut head = [0];
        stream.read_exact(&mut head).unwrap();
        assert_eq!(head, [1]);
        stream.get_mut().write_all(&[7]).unwrap();
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).unwrap();
        assert_eq!(rest.len(), 5 * 1024 * 1024 - 1);
    }
    daemon.join().unwrap();
    for (path, status) in [("POST /containers/create", "400"), ("GET /_ping", "502")] {
        let body = r#"{"HostConfig":{"CpusetCpus":"42"}}"#;
        let mut stream = dial(&first);
        write!(
            stream,
            "{path} HTTP/1.1\r\nHost: engine\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        assert!(headers(&mut BufReader::new(stream)).starts_with(&format!("HTTP/1.1 {status}")));
    }
    runner.stop_container_api_proxy("ci-a");
    assert!(!first.exists());
    assert!(second.exists());
}

// r[verify ci.container-proxy]
// r[verify ci.container-isolation]
// r[verify ci.task-labels]
#[test]
fn create_uses_current_placement_and_rejects_conflicts() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let placement = dir.path().join("cpuset");
    for cpuset in ["2,3", "6,7"] {
        fs::write(&placement, cpuset).unwrap();
        let value = rewrite_create(
            br#"{"Image":"example","HostConfig":{"Memory":4096}}"#,
            &placement,
            Some("owned"),
            Some("wrqquota.slice"),
        )
        .unwrap();
        assert_eq!(value["HostConfig"]["CpusetCpus"], cpuset);
        assert_eq!(value["HostConfig"]["Memory"], 4096);
        assert_eq!(value["HostConfig"]["CgroupParent"], "wrqquota.slice");
        assert_eq!(value["Labels"][TASK_OWNER_LABEL], "owned");
    }
    let legacy = br#"{"HostConfig":{"CgroupParent":"other.slice"}}"#;
    let legacy = rewrite_create(legacy, &placement, Some("owned"), None).unwrap();
    assert_eq!(legacy["HostConfig"]["CgroupParent"], "other.slice");
    for body in [
        "not JSON",
        r#"{"HostConfig":false}"#,
        r#"{"HOSTCONFIG":{},"HostConfig":{}}"#,
        r#"{"HostConfig":{"cpusetcpus":"0"}}"#,
        r#"{"HostConfig":{"cgroupparent":"other.slice"}}"#,
        r#"{"HostConfig":{"Privileged":true}}"#,
        r#"{"HostConfig":{"NetworkMode":"host"}}"#,
        r#"{"HostConfig":{"PidMode":"host"}}"#,
        r#"{"HostConfig":{"IpcMode":"host"}}"#,
        r#"{"labels":{},"Labels":null}"#,
        r#"{"Labels":false}"#,
    ] {
        rewrite_create(
            body.as_bytes(),
            &placement,
            Some("owned"),
            Some("wrqquota.slice"),
        )
        .expect_err(body);
    }
    fs::write(&placement, "").unwrap();
    rewrite_create(b"{}", &placement, None, None).unwrap_err();
    fs::remove_file(&placement).unwrap();
    rewrite_create(b"{}", &placement, None, None).unwrap_err();
}

#[test]
fn identifies_the_tools_volume_in_structured_mounts() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let cpuset = dir.path().join("cpuset");
    fs::write(&cpuset, "2,3").unwrap();
    let body = rewrite_create(
        br#"{"Ho\u017ftConfig":{"mount\u017f":[{"tYPE":"volume","source":"wrq-tools","target":"/opt/wrq/tools"}]}}"#,
        &cpuset,
        None,
        None,
    )
    .unwrap();
    assert!(has_tools_volume(&body["HostConfig"]));
    assert!(!has_tools_volume(&serde_json::json!({"Mounts": [
        {"Type": "bind", "Source": "/other/tools", "Target": "/opt/wrq/tools"}
    ]})));
}

#[test]
fn create_refuses_ambiguous_tools_mount_fields_even_when_one_is_null() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let cpuset = dir.path().join("cpuset");
    fs::write(&cpuset, "2,3").unwrap();
    for (body, field) in [
        (r#"{"HOSTCONFIG":null,"HostConfig":{}}"#, "HostConfig"),
        (r#"{"HostConfig":{"Binds":null,"binds":[]}}"#, "Binds"),
        (r#"{"HostConfig":{"Mounts":[],"mounts":null}}"#, "Mounts"),
        (
            r#"{"HostConfig":{"Mounts":[{"Type":null,"type":"volume"}]}}"#,
            "Type",
        ),
        (
            r#"{"HostConfig":{"Mounts":[{"Source":"wrq-tools","\u017fource":null}]}}"#,
            "Source",
        ),
        (
            r#"{"HostConfig":{"Mounts":[{"Target":null,"target":"/opt/wrq/tools"}]}}"#,
            "Target",
        ),
    ] {
        assert_eq!(
            rewrite_create(body.as_bytes(), &cpuset, None, None).unwrap_err(),
            format!("ambiguous {field}")
        );
    }
}

fn create_call(socket: &Path, body: &str) -> Client {
    let mut stream = dial(socket);
    write!(stream, "POST /v1.40/containers/create HTTP/1.1\r\nHost: engine\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    stream
}

fn read_create_body(engine: &mut BufReader<Client>, h: &str) -> Value {
    let length = h
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .unwrap()
        .parse()
        .unwrap();
    let mut bytes = vec![0; length];
    engine.read_exact(&mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn respond(engine: &mut BufReader<Client>, status: u16) {
    write!(
        engine.get_mut(),
        "HTTP/1.1 {status} reply\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
}

fn task(fake: &crate::MockEngine, name: &str, body: &Value) {
    let owner = body["Labels"][TASK_OWNER_LABEL].as_str().unwrap();
    let label = format!("{TASK_OWNER_LABEL}={owner}");
    assert_eq!(
        fake.docker(&["create", "--name", name, "--label", &label, "alpine"])
            .code,
        0
    );
}
