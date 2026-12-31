// r[verify api.submit-body]
#[test]
fn oversized_submit_is_rejected_before_the_body_arrives() {
    let fixture = Fixture::new();
    let mut socket = TcpStream::connect(&fixture.address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(socket, "POST /api/v1/client/submit HTTP/1.0\r\nHost: fixture\r\nContent-Type: multipart/form-data; boundary=x\r\nContent-Length: 68157441\r\n\r\n").unwrap();
    let mut response = [0; 512];
    let n = socket.read(&mut response).unwrap();
    assert!(String::from_utf8_lossy(&response[..n]).starts_with("HTTP/1.0 413"));
}

// r[verify api.submit-body]
#[test]
fn submit_rejects_wrong_media_and_corrupt_archive() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let fixture = Fixture::new();
    let request = "POST /api/v1/client/submit HTTP/1.0\r\nHost: fixture\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
    let mut socket = TcpStream::connect(&fixture.address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.0 415"), "{response}");

    for archive in ["", "not a gzip tar"] {
        let mut submission = crate::fixtures::container_submission("invalid").unwrap();
        submission.archive = STANDARD.encode(archive);
        let mut exec = Request::new("submit");
        exec.submission = Some(submission.clone());
        let expected = fixture.call(exec).unwrap_err();
        let input = wrq_api::client::wrq::client_submit::Request {
            id: Some(submission.id),
            project: Some(submission.source.project),
            worktree: Some(submission.source.worktree),
            agent: submission.source.agent,
            branch: submission.source.branch,
            repository: None,
            owner: None,
            name: Some(submission.name),
            args: submission.args,
            kind: None,
            configuration: None,
            size: None,
            identity: None,
            x_wrq_lease: None,
            x_wrq_lease_window: None,
            x_wrq_rerun_on_loss: None,
            x_wrq_critical: None,
            x_wrq_no_cache: None,
            x_wrq_expect_source_sha256: None,
            body: wrq_api::client::wrq::client_submit::Form {
                archive: wrq_api::types::UploadFile {
                    filename: None,
                    content_type: Some("application/gzip".into()),
                    contents: archive.as_bytes().to_vec().into(),
                },
                job_file: submission.job_file,
            },
        };
        let request = wrq_api::client::wrq::client_submit::request(
            &format!("http://{}", fixture.address),
            &input,
        )
        .unwrap();
        let mut socket = TcpStream::connect(&fixture.address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            socket,
            "POST {} HTTP/1.0\r\nHost: fixture\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n",
            request.uri().path_and_query().unwrap(),
            request.headers()["content-type"].to_str().unwrap(),
            request.body().len()
        )
        .unwrap();
        socket.write_all(request.body()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        assert!(!response.starts_with("HTTP/1.0 200"), "{response}");
        assert!(
            response.contains(&expected.to_string()),
            "{response}; expected {expected}"
        );
    }
}

// r[verify api.submit-query]
#[test]
fn submit_rejects_unbounded_or_invalid_metadata() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let fixture = Fixture::new();
    let submission = crate::fixtures::container_submission("id").unwrap();
    for (id, args, header) in [
        (None, vec![], ""),
        (Some("x".repeat(1025)), vec![], ""),
        (Some("id".into()), vec!["x".into(); 33], ""),
        (Some("id".into()), vec!["x".repeat(1025)], ""),
        (Some("id".into()), vec![], "X-Wrq-Rerun-On-Loss: yes\r\n"),
    ] {
        let input = wrq_api::client::wrq::client_submit::Request {
            id,
            project: Some("p".into()),
            worktree: Some("/w".into()),
            agent: None,
            branch: None,
            repository: None,
            owner: None,
            name: Some("gate".into()),
            args,
            kind: None,
            configuration: None,
            size: None,
            identity: None,
            x_wrq_lease: None,
            x_wrq_lease_window: None,
            x_wrq_rerun_on_loss: None,
            x_wrq_critical: None,
            x_wrq_no_cache: None,
            x_wrq_expect_source_sha256: None,
            body: wrq_api::client::wrq::client_submit::Form {
                archive: wrq_api::types::UploadFile {
                    filename: None,
                    content_type: None,
                    contents: STANDARD.decode(&submission.archive).unwrap().into(),
                },
                job_file: submission.job_file.clone(),
            },
        };
        let request = wrq_api::client::wrq::client_submit::request(
            &format!("http://{}", fixture.address),
            &input,
        )
        .unwrap();
        let mut socket = TcpStream::connect(&fixture.address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            socket,
            "POST {} HTTP/1.0\r\nHost: fixture\r\nContent-Type: {}\r\n{header}Content-Length: {}\r\n\r\n",
            request.uri().path_and_query().unwrap(),
            request.headers()["content-type"].to_str().unwrap(),
            request.body().len()
        )
        .unwrap();
        socket.write_all(request.body()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.0 400"), "{response}");
    }
}

// r[verify api.submit-model]
#[test]
fn model_submit_rejects_partial_or_mismatched_metadata() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let fixture = Fixture::new();
    let submission = crate::fixtures::container_submission("model-mismatch").unwrap();
    let input = wrq_api::client::wrq::client_submit::Request {
        id: Some(submission.id),
        project: Some(submission.source.project),
        worktree: Some(submission.source.worktree),
        agent: None,
        branch: None,
        repository: None,
        owner: None,
        name: Some(submission.name),
        args: vec![],
        kind: None,
        configuration: None,
        size: None,
        identity: None,
        x_wrq_lease: None,
        x_wrq_lease_window: None,
        x_wrq_rerun_on_loss: None,
        x_wrq_critical: None,
        x_wrq_no_cache: None,
        x_wrq_expect_source_sha256: None,
        body: wrq_api::client::wrq::client_submit::Form {
            archive: wrq_api::types::UploadFile {
                filename: None,
                content_type: Some("application/gzip".into()),
                contents: STANDARD.decode(submission.archive).unwrap().into(),
            },
            job_file: submission.job_file,
        },
    };
    let request = wrq_api::client::wrq::client_submit::request(
        &format!("http://{}", fixture.address),
        &input,
    )
    .unwrap();
    for extra in [
        "&kind=tla",
        "&kind=tla&configuration=Spec.cfg&identity=tlx%20abc",
    ] {
        let mut socket = TcpStream::connect(&fixture.address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            socket,
            "POST {}{} HTTP/1.0\r\nHost: fixture\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n",
            request.uri().path_and_query().unwrap(),
            extra,
            request.headers()["content-type"].to_str().unwrap(),
            request.body().len()
        )
        .unwrap();
        socket.write_all(request.body()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.0 400"), "{response}");
    }
}

#[test]
fn generated_submit_matches_exec_and_retries() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let _fake = wrq_runner::MockEngine::install();
    let exec = Fixture::new();
    let http = Fixture::new();
    let mut submission = crate::fixtures::container_submission("http-submit").unwrap();
    submission.lease = Some("secret-lease".into());
    submission.rerun_on_loss = true;
    submission.lease_window_ms = Some(1_320_500);
    submission.source.owner = Some("guest".into());
    submission.args = vec!["first".into(), "second,arg".into()];
    let mut call = Request::new("submit");
    call.submission = Some(submission.clone());
    let expected = exec.call(call).unwrap();
    let input = wrq_api::client::wrq::client_submit::Request {
        id: Some(submission.id.clone()),
        project: Some(submission.source.project.clone()),
        worktree: Some(submission.source.worktree.clone()),
        agent: submission.source.agent.clone(),
        branch: submission.source.branch.clone(),
        repository: None,
        owner: submission.source.owner.clone(),
        name: Some(submission.name.clone()),
        args: submission.args.clone(),
        kind: None,
        configuration: None,
        size: None,
        identity: None,
        x_wrq_lease: submission.lease.clone(),
        x_wrq_lease_window: submission.lease_window_ms.map(|ms| format!("{ms}ms")),
        x_wrq_rerun_on_loss: submission.rerun_on_loss.then(|| "true".into()),
        x_wrq_critical: submission.critical.then(|| "true".into()),
        x_wrq_no_cache: None,
        x_wrq_expect_source_sha256: None,
        body: wrq_api::client::wrq::client_submit::Form {
            archive: wrq_api::types::UploadFile {
                filename: None,
                content_type: Some("application/gzip".into()),
                contents: STANDARD.decode(&submission.archive).unwrap().into(),
            },
            job_file: submission.job_file.clone(),
        },
    };
    for (header, override_value, status) in [
        ("X-Wrq-Lease-Window-Ms", Some("1320500"), "400"),
        ("X-Wrq-Lease-Window", Some("1320500"), "400"),
        ("X-Wrq-Lease-Window", Some("1ns"), "400"),
        ("X-Wrq-Lease-Window", None, "200"),
        ("X-Wrq-Lease-Window", None, "200"),
    ] {
        let request = wrq_api::client::wrq::client_submit::request(
            &format!("http://{}", http.address),
            &input,
        )
        .unwrap();
        let mut socket = TcpStream::connect(&http.address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(socket, "POST {} HTTP/1.0\r\nHost: fixture\r\nContent-Type: {}\r\nX-Wrq-Lease: {}\r\n{header}: {}\r\nX-Wrq-Rerun-On-Loss: {}\r\nContent-Length: {}\r\n\r\n", request.uri().path_and_query().unwrap(), request.headers()["content-type"].to_str().unwrap(), request.headers()["x-wrq-lease"].to_str().unwrap(), override_value.unwrap_or(request.headers()["x-wrq-lease-window"].to_str().unwrap()), request.headers()["x-wrq-rerun-on-loss"].to_str().unwrap(), request.body().len()).unwrap();
        socket.write_all(request.body()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(
            headers.starts_with(&format!("HTTP/1.0 {status}")),
            "{response}"
        );
        if status != "200" {
            continue;
        }
        let actual: serde_json::Value = serde_json::from_str(body).unwrap();
        let typed: wrq_api::types::ClientStatus =
            serde_json::from_value(serde_json::to_value(&expected).unwrap()).unwrap();
        let mut expected = serde_json::to_value(typed).unwrap()["jobs"][0].clone();
        let mut actual = actual["jobs"][0].clone();
        assert!(
            wrq_core::UnixMillis::from_utc_text(actual["lease_until"].as_str().unwrap())
                .unwrap()
                .as_millis()
                >= wrq_core::UnixMillis::from_utc_text(actual["submitted_at"].as_str().unwrap())
                    .unwrap()
                    .as_millis()
                    + 1_320_500
        );
        // Separate coordinator roots and submission clocks are fixture-specific.
        for key in ["tree", "submitted_at", "lease_until"] {
            actual.as_object_mut().unwrap().remove(key);
            expected.as_object_mut().unwrap().remove(key);
        }
        assert_eq!(actual, expected);
        assert_eq!(actual["source"]["owner"], "guest");
    }
    let mut status = Request::new("status");
    status.id = Some(submission.id.clone());
    assert!(http.call(status).unwrap().jobs[0].rerun_on_loss);
    let (code, detail) = http.get("/api/v1/jobs/http-submit");
    assert_eq!(code, 200);
    assert_eq!(detail["source"]["owner"], "guest");
}
