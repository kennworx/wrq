#[test]
fn pool_intake_exec_waits_for_the_eligible_runner_without_blocking_status() {
    use std::time::Duration;

    let mut rig = Rig::new(&["linux/amd64", "linux/arm64"]);
    let mount = tempfile::tempdir_in("../../tmp").unwrap();
    let eligible = |id| {
        let mut submission = container(id);
        submission.job_file.push_str("\nplatforms=['linux/amd64']");
        submission
    };
    let mut live = eligible("live");
    live.lease = Some("lease".into());
    rig.submit(live);
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", mount.path());
    let (entered, waiting) = std::sync::mpsc::sync_channel(1);
    let (resume, blocked) = std::sync::mpsc::sync_channel(0);
    let blocked = Mutex::new(blocked);
    rig.remotes.insert(
        "0".into(),
        Arc::new(Scripted(Box::new(move |request| {
            if request.verb == crate::runner_image_fence::RESERVE_BOUND {
                entered.send(()).unwrap();
                blocked
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap();
            }
            reply_of("0")
        }))),
    );
    rig.remotes.insert(
        "1".into(),
        Arc::new(Scripted(Box::new(|request| {
            panic!("ineligible host received {}", request.verb)
        }))),
    );
    rig.coordinator.runners.clone_from(&rig.remotes);
    let mut submit = crate::Request::new("submit");
    submit.submission = Some(eligible("pending"));
    let (_lock, listener, _) = crate::service::claim(rig.root.path()).unwrap();
    let acceptor =
        crate::service::SocketAcceptor::new(listener, 256 * 1024, Duration::from_secs(2));
    let root = rig.root.path().to_owned();
    let client = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        crate::proxy(
            &root,
            "submit",
            std::io::Cursor::new(serde_json::to_vec(&submit).unwrap()),
            &mut bytes,
        )
        .unwrap();
        serde_json::from_slice::<crate::Response>(&bytes).unwrap()
    });
    let (server, submit) = acceptor
        .receive
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    crate::pool_service::respond_socket(
        &mut rig.coordinator,
        &rig.remotes,
        server,
        &submit,
        &crate::http::ListSnapshots::shared("0"),
    );
    assert!(rig.coordinator.state.jobs.get("pending").is_none());
    assert!(!client.is_finished());
    let started = std::time::Instant::now();
    while waiting.try_recv().is_err() {
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "runner did not reserve"
        );
        rig.coordinator
            .advance_pool_intake(&rig.remotes, 1)
            .unwrap();
        std::thread::yield_now();
    }
    rig.coordinator
        .handle(&crate::Request::new("status"), 2)
        .unwrap();
    let mut wait = crate::Request::new("wait");
    wait.id = Some("live".into());
    wait.lease = Some("lease".into());
    assert_eq!(
        rig.coordinator.handle(&wait, 2).unwrap().jobs[0].lease_until,
        120_002
    );
    resume.send(()).unwrap();
    while !rig.coordinator.state.jobs.contains_key("pending") {
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "reservation did not complete"
        );
        rig.coordinator
            .advance_pool_intake(&rig.remotes, 3)
            .unwrap();
        std::thread::yield_now();
    }
    let response = client.join().unwrap();
    assert!(response.error.is_none());
    assert_eq!(response.jobs[0].id, "pending");
}

#[test]
fn pool_intake_http_deadline_names_the_silent_host_and_release_keeps_retrying() {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    let mount = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", mount.path());
    let remote = rig.remotes["1"].clone();
    let answers = Arc::new(AtomicBool::new(false));
    let released = answers.clone();
    rig.remotes.insert(
        "1".into(),
        Arc::new(Scripted(Box::new(move |request| {
            let reply = remote.call(request)?;
            if matches!(
                request.verb.as_str(),
                crate::runner_image_fence::RESERVE_BOUND | crate::runner_image_fence::RELEASE_KNOWN
            ) && !released.load(Ordering::SeqCst)
            {
                bail!("runner transport: timed out");
            }
            Ok(reply)
        }))),
    );
    rig.coordinator.runners.clone_from(&rig.remotes);
    let http = &mut crate::http::HttpServer::bind("127.0.0.1:0", rig.root.path(), "0").unwrap();
    let mut submit = crate::Request::new("submit");
    submit.submission = Some(container("partial"));
    let address = http.address();
    let input = submit.submission.clone().unwrap();
    let client = std::thread::spawn(move || http_intake_refusal(&address, input));
    let start = std::time::Instant::now();
    while rig.coordinator.deferred_intake.is_none() {
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        http.poll(&mut rig.coordinator).unwrap();
        std::thread::yield_now();
    }
    let now = crate::service::now();
    let deadline = now + 600_000;
    let began = std::time::Instant::now();
    while !rig.called("0 runner-images-release-known") {
        assert!(began.elapsed() < std::time::Duration::from_secs(2));
        rig.step(now);
    }
    rig.step(now + 1_000);
    assert!(!client.is_finished());
    rig.step(deadline);
    let response = client.join().unwrap();
    assert_eq!(response.code, 75);
    assert!(response.error.unwrap().contains("release unconfirmed on 1"));
    assert!(!rig.coordinator.state.jobs.contains_key("partial"));
    let journal = rusqlite::Connection::open(rig.root.path().join("pool-image-intake.sqlite")).unwrap();
    let held = || {
        journal
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pool_binding WHERE attempt='partial')",
                [],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
    };
    assert!(held());
    rig.step(deadline + 1_000);
    assert!(rig.called("1 runner-images-release-known"));
    assert!(held());
    let retry = http.enqueue_test_operation(Some(submit.clone()));
    http.poll(&mut rig.coordinator).unwrap();
    let Err(error) = retry.try_recv().unwrap() else {
        panic!("accepted retry before release proof")
    };
    assert!(error
        .to_string()
        .contains("previous image reservation still held"));

    answers.store(true, Ordering::SeqCst);
    rig.step(deadline + 2_000);
    assert!(!held());
    let retry = http.enqueue_test_operation(Some(submit));
    http.poll(&mut rig.coordinator).unwrap();
    let started = std::time::Instant::now();
    let answer = loop {
        if let Ok(result) = retry.try_recv() {
            break result.unwrap();
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        rig.step(crate::service::now());
    };
    assert_eq!(answer.response.jobs[0].id, "partial");
    assert!(rig.coordinator.state.jobs.contains_key("partial"));
}

fn http_intake_refusal(address: &str, input: crate::Submission) -> crate::Response {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use wrq_api::client::wrq::client_submit;
    let request = client_submit::request(
        &format!("http://{address}"),
        &client_submit::Request {
            id: Some(input.id),
            project: Some(input.source.project),
            worktree: Some(input.source.worktree),
            name: Some(input.name),
            args: vec![],
            agent: None,
            branch: None,
            repository: None,
            owner: None,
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
            body: client_submit::Form {
                job_file: input.job_file,
                archive: wrq_api::types::UploadFile {
                    filename: None,
                    content_type: Some("application/gzip".into()),
                    contents: STANDARD.decode(input.archive).unwrap().into(),
                },
            },
        },
    )
    .unwrap();
    let Err(ureq::Error::Status(status, response)) = ureq::post(&request.uri().to_string())
        .timeout(std::time::Duration::from_secs(3))
        .set(
            "Content-Type",
            request.headers()["content-type"].to_str().unwrap(),
        )
        .send_bytes(request.body())
    else {
        panic!("expected HTTP intake refusal")
    };
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut response.into_reader(), &mut bytes).unwrap();
    let stream: wrq_api::client::ByteStream = Box::pin(tokio_stream::iter([Ok(bytes.into())]));
    let response = axum::http::Response::builder()
        .status(status)
        .body(stream)
        .unwrap();
    let client = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let Err(wrq_api::client::Error::Unlisted { status, body }) =
        client.block_on(client_submit::response(response))
    else {
        panic!("expected a definite refusal body from the submit client");
    };
    assert_eq!(status, 409);
    serde_json::from_slice(&body).unwrap()
}
