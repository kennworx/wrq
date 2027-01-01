#[test]
fn client_capabilities_contract_matches_exec_response() {
    assert!(
        wrq_api::api::wrq::document()["paths"]["/api/v1/client/capabilities"]["get"].is_object()
    );
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut config = crate::store_tests::state().ledger.config().clone();
    config.tla.tlx_rev = Some("revision".into());
    config.tla.jar_version = Some("jars".into());
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let json = serde_json::to_value(
        coordinator
            .handle(&Request::new("capabilities"), 1)
            .unwrap(),
    )
    .unwrap();
    let generated: wrq_api::types::ClientCapabilities =
        serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(generated).unwrap(), json);
}

#[test]
fn client_version_contract_matches_exec_response() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let binary = crate::switch::binary_of(dir.path(), &crate::switch::running_version());
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    std::fs::write(&binary, b"client binary").unwrap();
    let config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let response = coordinator.handle(&Request::new("version"), 1).unwrap();
    let json = serde_json::to_value(response).unwrap();
    assert_eq!(json["version"], wrq_core::PROTOCOL_VERSION);
    assert_eq!(
        json["runner_sha256"],
        crate::download::checksum(dir.path()).unwrap().1
    );
    assert!(json["runner_version"].is_string());
    let generated: wrq_api::types::ClientVersion = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(generated).unwrap(), json);
}

#[test]
fn client_status_contract_matches_exec_response() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let mut submit = Request::new("submit");
    submit.submission = Some(submission());
    coordinator.handle(&submit, 0).unwrap();
    let json =
        serde_json::to_value(coordinator.handle(&Request::new("status"), 1).unwrap()).unwrap();
    let generated: wrq_api::types::ClientStatus = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(generated).unwrap(), json);

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::progress_tests::coordinator(&dir);
    crate::progress_tests::running_tla(&mut coordinator);
    let job = coordinator.state.jobs.values_mut().next().unwrap();
    job.contact = wrq_core::JobContact::LostContact { since_ms: 123 };
    job.expectation = Some(wrq_core::Expectation::Fail("Safety".into()));
    job.outcome = Some(Outcome::Failed(17));
    let mut hold = Request::new("queue-hold");
    hold.reason = Some("maintenance".into());
    coordinator.handle(&hold, 5).unwrap();
    let json =
        serde_json::to_value(coordinator.handle(&Request::new("status"), 90_000).unwrap()).unwrap();
    let generated: wrq_api::types::ClientStatus = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(generated).unwrap(), json);
}

#[test]
fn client_ls_contract_matches_exec_response() {
    let document = wrq_api::api::wrq::document();
    assert!(document["paths"]["/api/v1/client/ls"]["get"].is_object());
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    for (id, phase, worktree) in [
        ("queued", Phase::Queued, "/a"),
        ("running", Phase::Running, "/a"),
        ("ended", Phase::Ended, "/b"),
        ("paused", Phase::Paused, "/b"),
    ] {
        let mut job = submission();
        job.id = id.into();
        job.source.worktree = worktree.into();
        let mut submit = Request::new("submit");
        submit.submission = Some(job);
        coordinator.handle(&submit, 0).unwrap();
        let job = coordinator.state.jobs.get_mut(id).unwrap();
        job.phase = phase;
        job.outcome = match phase {
            Phase::Ended => Some(Outcome::Failed(17)),
            Phase::Paused => Some(Outcome::Paused(wrq_runner::Pause::new(
                wrq_runner::PauseKind::Requested,
                "paused on request",
            ))),
            _ => None,
        };
    }
    for (worktree, id, expected) in [
        (None, None, 4),
        (Some("/a"), None, 2),
        (Some("/b"), None, 2),
        (Some("/missing"), None, 0),
        (None, Some("ended"), 1),
        (Some("/a"), Some("ended"), 0),
    ] {
        let mut request = Request::new("ls");
        request.worktree = worktree.map(str::to_owned);
        request.id = id.map(str::to_owned);
        let response = coordinator.handle(&request, 1).unwrap();
        assert_eq!(response.jobs.len(), expected);
        let json = serde_json::to_value(response).unwrap();
        let generated: wrq_api::types::ClientStatus = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(generated).unwrap(), json);
    }
}

pub(crate) fn submission() -> Submission {
    Submission { id: "job-1".into(), source: Source { project: "test".into(), worktree: "/a".into(), agent: Some("agent".into()), branch: None, repository: None, owner: None, },
        job_file: "[jobs.gate]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'".into(),
        name: "gate".into(), args: vec![], archive: crate::archive_tests::archive_files(&[("hello", "hello"), ("compose.yml", "services: {job: {}}")]), lease: Some("secret".into()), lease_window_ms: None, rerun_on_loss: false, critical: false, no_cache: false, tla: None, expect_source_sha256: None }
}
