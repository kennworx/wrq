use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};

fn model_fixture() -> Fixture {
    Fixture::with_state(|coordinator| {
        let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\nrefuse_run=false").unwrap();
        coordinator.state.ledger = wrq_core::Ledger::new(config);
    })
}

fn submit(
    fixture: &Fixture,
    submission: &crate::Submission,
    kind: Option<&str>,
) -> (u16, serde_json::Value) {
    let model = submission.tla.as_ref();
    let input = wrq_api::client::wrq::client_submit::Request {
        id: Some(submission.id.clone()),
        project: Some(submission.source.project.clone()),
        worktree: Some(submission.source.worktree.clone()),
        agent: submission.source.agent.clone(),
        branch: submission.source.branch.clone(),
        repository: None,
        owner: None,
        name: Some(submission.name.clone()),
        args: submission.args.clone(),
        kind: kind.map(str::to_owned),
        configuration: model.map(|m| m.configuration.clone()),
        identity: model.map(|m| m.identity.clone()),
        size: model.and_then(|m| m.size.map(|size| format!("{size:?}").to_lowercase())),
        x_wrq_lease: submission.lease.clone(),
        x_wrq_lease_window: submission.lease_window_ms.map(|ms| format!("{ms}ms")),
        x_wrq_rerun_on_loss: submission.rerun_on_loss.then(|| "true".into()),
        x_wrq_critical: submission.critical.then(|| "true".into()),
        x_wrq_no_cache: submission.no_cache.then(|| "true".into()),
        x_wrq_expect_source_sha256: submission.expect_source_sha256.clone(),
        body: wrq_api::client::wrq::client_submit::Form {
            archive: wrq_api::types::UploadFile {
                filename: None,
                content_type: Some("application/gzip".into()),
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
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        socket,
        "POST {} HTTP/1.0\r\nHost: fixture\r\nContent-Type: {}\r\n",
        request.uri().path_and_query().unwrap(),
        request.headers()["content-type"].to_str().unwrap()
    )
    .unwrap();
    if let Some(lease) = &submission.lease {
        write!(socket, "X-Wrq-Lease: {lease}\r\n").unwrap();
    }
    write!(socket, "Content-Length: {}\r\n\r\n", request.body().len()).unwrap();
    socket.write_all(request.body()).unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    (
        headers.split_whitespace().nth(1).unwrap().parse().unwrap(),
        serde_json::from_str(body).unwrap_or_default(),
    )
}

#[test]
fn submit_still_uses_the_operation_channel() {
    let fixture = model_fixture();
    let submission = crate::manager_tests::tla_submission();
    let before = fixture.ask_count.load(Ordering::Relaxed);
    assert_eq!(submit(&fixture, &submission, Some("tla")).0, 200);
    assert_eq!(fixture.ask_count.load(Ordering::Relaxed) - before, 1);
}

#[test]
fn model_submit_tla_and_quint_match_exec() {
    for (kind, mut submission) in [
        ("tla", crate::manager_tests::tla_submission()),
        ("quint", crate::manager_tests::quint_submission()),
    ] {
        submission.tla.as_mut().unwrap().size = Some(wrq_core::Size::Small);
        let exec = model_fixture();
        let http = model_fixture();
        let mut request = Request::new("submit");
        request.submission = Some(submission.clone());
        let expected = exec.call(request).unwrap();
        let (status, actual) = submit(&http, &submission, Some(kind));
        assert_eq!(status, 200, "{actual}");
        assert_eq!(actual["jobs"][0]["id"], expected.jobs[0].id);
        assert_eq!(
            actual["jobs"][0]["tla"],
            serde_json::to_value(&expected.jobs[0].tla).unwrap()
        );
    }
}

// r[verify api.submit-retry]
#[test]
fn model_submit_idempotence_and_worktree_scope() {
    let fixture = model_fixture();
    let mut submission = crate::manager_tests::tla_submission();
    let reply = submit(&fixture, &submission, Some("tla"));
    assert_eq!(reply.0, 200, "{:?}", reply.1);
    assert_eq!(submit(&fixture, &submission, Some("tla")).0, 200);
    submission.source.worktree = "/different".into();
    assert_eq!(submit(&fixture, &submission, Some("tla")).0, 200);
    let mut cancel = Request::new("cancel");
    cancel.id = Some(submission.id);
    cancel.worktree = Some("/unrelated".into());
    fixture.call(cancel).unwrap_err();
}

#[test]
fn model_submit_lease_header() {
    let fixture = model_fixture();
    let mut submission = crate::manager_tests::tla_submission();
    submission.lease = Some("secret".into());
    let reply = submit(&fixture, &submission, Some("tla"));
    assert_eq!(reply.0, 200, "{:?}", reply.1);
    let mut renewal = Request::new("wait");
    renewal.id = Some(submission.id.clone());
    renewal.worktree = Some(submission.source.worktree.clone());
    renewal.lease = Some("wrong".into());
    fixture.call(renewal).unwrap_err();
    let mut renewal = Request::new("wait");
    renewal.id = Some(submission.id);
    renewal.worktree = Some(submission.source.worktree);
    renewal.lease = Some("secret".into());
    fixture.call(renewal).unwrap();
}

// r[verify api.submit-body]
#[test]
fn model_submit_limits_and_media() {
    let fixture = Fixture::new();
    let mut submission = crate::manager_tests::tla_submission();
    submission.tla.as_mut().unwrap().identity = "x".repeat(1025);
    assert_eq!(submit(&fixture, &submission, Some("tla")).0, 400);
    submission.tla.as_mut().unwrap().identity = "tlx abc".into();
    for size in [wrq_core::Size::Medium, wrq_core::Size::Big] {
        submission.tla.as_mut().unwrap().size = Some(size);
        assert_eq!(submit(&model_fixture(), &submission, Some("tla")).0, 400);
    }
    submission.job_file = "x".repeat(65_537);
    assert_eq!(submit(&fixture, &submission, Some("tla")).0, 413);
    assert_eq!(fixture.raw("POST", "/api/v1/client/submit").0, 415);
}

// r[verify api.submit-model]
#[test]
fn container_submit_without_model_metadata_is_unchanged() {
    let fixture = Fixture::new();
    let submission = crate::fixtures::container_submission("old-container").unwrap();
    assert_eq!(submit(&fixture, &submission, None).0, 200);
}
