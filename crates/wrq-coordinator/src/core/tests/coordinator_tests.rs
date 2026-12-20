use crate::{Coordinator, Request, Source, SqliteStore, Store, Submission};
use wrq_runner::{Outcome, Phase};

#[test]
fn a_request_without_host_still_parses() {
    let mut value = serde_json::to_value(Request::new("images-inventory")).unwrap();
    value.as_object_mut().unwrap().remove("host");
    let request: Request = serde_json::from_value(value).unwrap();
    assert!(request.host.is_none());
}

#[test]
fn a_combined_service_rejects_a_different_host() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.local_host = Some("local".into());
    let mut request = Request::new("images-inventory");
    request.host = Some("not-this-host".into());
    let error = coordinator.handle(&request, 0).unwrap_err().to_string();
    assert!(error.contains("not-this-host"), "{error}");
    assert!(fake.calls().is_empty());
}

#[test]
fn adoption_requires_preview_host_from_the_same_service() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.local_host = Some("first".into());
    let preview = coordinator
        .handle(&Request::new("images-inventory"), 0)
        .unwrap();
    assert_eq!(preview.host.as_deref(), Some("first"));
    coordinator.local_host = Some("second".into());
    for host in [None, Some("first")] {
        let mut request = Request::new("images-adopt-host");
        request.host = host.map(str::to_owned);
        request.image_ids = Some(vec![]);
        assert!(coordinator.handle(&request, 0).is_err());
    }
    assert!(!fake.calls().iter().any(|call| call.contains("image rm")));
}

#[test]
fn coordinator_images_plan_refuses_without_retention_metadata() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image("wrq-job:current", dir.path());
    let config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let error = coordinator
        .handle(&Request::new("images-plan"), 1)
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("image retention metadata is not recorded yet"));
    let inventory = coordinator
        .handle(&Request::new("images-inventory"), 1)
        .unwrap()
        .image_inventory
        .unwrap();
    assert!(inventory.contains("unlabelled wrq-job:current"));
    assert_eq!(fake.docker(&["image", "rm", "wrq-job:current"]).code, 0);
}

#[test]
fn a_pool_coordinator_refuses_adoption_as_unsupported() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
    let error = coordinator
        .handle(&Request::new("images-adopt-preview"), 1)
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("unsupported: regenerate the preview"));
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn adoption_and_preview_use_the_combined_service_policy() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image("wrq-old:latest", dir.path());
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.local_host = Some("local".into());
    let mut request = Request::new("images-inventory");
    request.min_age_s = Some(0);
    let preview = coordinator.handle(&request, u64::MAX).unwrap();
    assert!(preview.image_inventory.unwrap().contains("wrq-old"));
    request.image_ids = Some(
        preview
            .adoption_preview
            .unwrap()
            .images
            .into_iter()
            .map(|image| image.id)
            .collect(),
    );
    assert!(!fake.calls().iter().any(|call| call.contains("image rm")));
    request.verb = "images-adopt-host".into();
    request.host = Some("local".into());
    let report = coordinator
        .handle(&request, u64::MAX)
        .unwrap()
        .adopt_report
        .unwrap();
    assert_eq!(report.removed.len(), 1, "{report:?}");
}

#[test]
fn dangling_adoption_requires_the_flag_and_docker_listing() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image("parent:tag", dir.path());
    let container = fake.docker(&["create", "parent:tag"]);
    let child = fake.docker(&["commit", container.text().trim()]);
    let child_id = child.text().trim().to_owned();
    assert_eq!(fake.docker(&["rm", container.text().trim()]).code, 0);
    let parent = fake.untagged_image("parent:tag", &[]);
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.local_host = Some("local".into());
    let mut request = Request::new("images-adopt-host");
    request.host = Some("local".into());
    request.min_age_s = Some(0);
    request.image_ids = Some(vec![child_id.clone()]);
    let without = coordinator
        .handle(&request, u64::MAX)
        .unwrap()
        .adopt_report
        .unwrap();
    assert_eq!(without.removed, Vec::<String>::new());
    request.dangling = true;
    let with = coordinator
        .handle(&request, u64::MAX)
        .unwrap()
        .adopt_report
        .unwrap();
    assert_eq!(with.removed, [child_id]);
    assert_eq!(fake.docker(&["image", "rm", &parent]).code, 0);
}

#[test]
fn removing_a_settled_lease_tolerates_missing_and_unleased_jobs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.remove_settled_lease("missing");
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = Phase::Ended;
    job.lease = None;
    coordinator.remove_settled_lease("job-1");
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = Phase::Running;
    coordinator.remove_settled_lease("job-1");
}

#[test]
fn in_memory_lease_deadlines_are_keyed_and_removable() {
    let mut deadlines = crate::coordinator::LeaseDeadlines::default();
    assert_eq!(deadlines.deadline("one", "secret"), None);
    deadlines.renew("one", "secret", 10, 20);
    deadlines.renew("one", "other", 15, 20);
    assert_eq!(deadlines.deadline("one", "secret"), Some(30));
    assert_eq!(deadlines.deadline("one", "other"), Some(35));
    deadlines.remove("one", "secret");
    assert_eq!(deadlines.deadline("one", "secret"), None);
    assert_eq!(deadlines.deadline("one", "other"), Some(35));
}

#[test]
fn renewals_do_not_save_and_restart_refreshes_lease() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config.clone(),
        120_000,
    )
    .unwrap();
    let mut submit = Request::new("submit");
    submit.submission = Some(submission());
    let id = submit.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&submit, 1).unwrap();
    assert!(coordinator.store.line(None).starts_with("saves=1 "));
    let revision = coordinator.revision;
    let mut wait = Request::new("wait");
    wait.id = Some(id.clone());
    wait.lease = Some("secret".into());
    for now in 2..102 {
        let reply = coordinator.handle(&wait, now).unwrap();
        assert_eq!(reply.jobs[0].lease_until, now + 120_000);
    }
    assert_eq!(coordinator.revision, revision);
    assert_eq!(
        coordinator
            .snapshot_with_leases()
            .jobs
            .get(&id)
            .unwrap()
            .lease_until,
        120_101
    );
    assert!(coordinator.store.line(None).starts_with("saves=0 "));
    assert_eq!(coordinator.expired(120_001), Vec::<String>::new());
    assert_eq!(coordinator.expired(120_101), vec![id.clone()]);
    let saved = SqliteStore::open(&path).unwrap().load().unwrap().unwrap();
    assert_eq!(saved.jobs.get(&id).unwrap().lease_until, 120_001);
    drop(coordinator);
    let mut reopened = Coordinator::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let deadline = reopened.lease_deadlines.deadline(&id, "secret").unwrap();
    assert_eq!(
        reopened
            .snapshot_with_leases()
            .jobs
            .get(&id)
            .unwrap()
            .lease_until,
        deadline
    );
    assert!(deadline >= crate::service::now() + 119_000);
    reopened.cancel_expired(deadline - 1).unwrap();
    assert!(reopened.store.line(None).starts_with("saves=0 "));
    assert_ne!(reopened.state.jobs.get(&id).unwrap().phase, Phase::Ended);
    reopened.cancel_expired(deadline).unwrap();
    assert!(reopened.store.line(None).starts_with("saves=1 "));
    assert_eq!(
        reopened.state.jobs.get(&id).unwrap().outcome,
        Some(Outcome::Cancelled)
    );
    assert_eq!(
        reopened
            .store
            .load()
            .unwrap()
            .unwrap()
            .jobs
            .get(&id)
            .unwrap()
            .outcome,
        Some(Outcome::Cancelled)
    );
    let mut renew = Request::new("wait");
    renew.id = Some(id.clone());
    renew.lease = Some("secret".into());
    let revision = reopened.revision;
    reopened.handle(&renew, deadline + 1).unwrap();
    assert_eq!(reopened.lease_deadlines.deadline(&id, "secret"), None);
    renew.lease = Some("wrong".into());
    reopened.handle(&renew, deadline + 1).unwrap_err();
    renew.lease = Some("secret".into());
    renew.id = Some("missing".into());
    reopened.handle(&renew, deadline + 1).unwrap_err();
    assert_eq!(reopened.revision, revision);
    assert!(reopened.store.line(None).starts_with("saves=0 "));
}

#[test]
fn submit_bounds_client_lease_windows_and_requires_a_lease() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut job = submission();
    job.id = "new-lease".into();
    let mut submit = Request::new("submit");
    for (lease, window, reason) in [
        (Some("secret"), 3_601_000, "longer than 3600 seconds"),
        (Some("secret"), u64::MAX, "longer than 3600 seconds"),
        (None, 1_440_000, "requires a foreground lease"),
    ] {
        job.lease = lease.map(str::to_owned);
        job.lease_window_ms = Some(window);
        submit.submission = Some(job.clone());
        let error = coordinator.handle(&submit, 1).unwrap_err();
        assert!(error.to_string().contains(reason), "{error:#}");
        assert!(!coordinator.state.jobs.contains_key(&job.id));
    }
    job.lease = Some("secret".into());
    job.lease_window_ms = Some(3_600_000);
    submit.submission = Some(job);
    let reply = coordinator.handle(&submit, 1).unwrap();
    assert_eq!(reply.jobs[0].lease_until, 3_600_001);
}

#[test]
fn longer_foreground_window_survives_restart_and_is_renewed() {
    const SERVER: u64 = 120_000;
    const WINDOW: u64 = 1_320_500;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let config = crate::store_tests::state().ledger.config().clone();
    let open = || {
        Coordinator::open(
            SqliteStore::open(&path).unwrap(),
            dir.path().into(),
            config.clone(),
            SERVER,
        )
        .unwrap()
    };
    let mut coordinator = open();
    let mut job = submission();
    job.lease_window_ms = Some(WINDOW);
    let mut submit = Request::new("submit");
    submit.submission = Some(job);
    coordinator.handle(&submit, 1).unwrap();
    assert!(coordinator.expired(1 + SERVER).is_empty());
    drop(coordinator);

    let restart = crate::service::now();
    let mut reopened = open();
    let reconnect_at = restart + WINDOW - 1;
    reopened.cancel_expired(reconnect_at).unwrap();
    let mut renew = Request::new("wait");
    renew.id = Some("job-1".into());
    renew.worktree = Some("/a".into());
    renew.lease = Some("secret".into());
    let job = &reopened.handle(&renew, reconnect_at).unwrap().jobs[0];
    assert_eq!(job.phase, Phase::Queued);
    assert_eq!(job.lease_until, reconnect_at + WINDOW);
    assert!(reopened.expired(reconnect_at + WINDOW - 1).is_empty());
    reopened.cancel_expired(reconnect_at + WINDOW).unwrap();
    let saved = reopened.store.load().unwrap().unwrap();
    assert_eq!(saved.jobs["job-1"].outcome, Some(Outcome::Cancelled));
    assert!(saved.jobs["job-1"].lease_expired);
}

#[test]
fn targeted_submit_and_cancel_update_in_memory_lease() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut submit = Request::new("submit");
    let mut job = submission();
    job.id = "leased-new".into();
    submit.submission = Some(job);
    coordinator.handle(&submit, 10).unwrap();
    assert_eq!(
        coordinator.lease_deadlines.deadline("leased-new", "secret"),
        Some(120_010)
    );
    let mut cancel = Request::new("cancel");
    cancel.id = Some("leased-new".into());
    coordinator.handle(&cancel, 11).unwrap();
    assert_eq!(
        coordinator.lease_deadlines.deadline("leased-new", "secret"),
        None
    );
}

#[test]
fn submit_avoids_full_state_checkpoint() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut request = Request::new("submit");
    let mut job = submission();
    job.id = "another-job".into();
    request.submission = Some(job);
    crate::coordinator::TEST_CLONES.set(0);
    crate::coordinator::TEST_STATE_SERIALIZATIONS.set(0);
    coordinator.handle(&request, 1).unwrap();
    assert_eq!(crate::coordinator::TEST_CLONES.get(), 0);
    assert_eq!(crate::coordinator::TEST_STATE_SERIALIZATIONS.get(), 0);
}

#[test]
fn targeted_submit_and_cancel_restore_after_save_failure() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_save BEFORE UPDATE ON state BEGIN SELECT RAISE(ABORT, 'fault'); END;",
    )
    .unwrap();
    let before = serde_json::to_value(&coordinator.state).unwrap();
    let mut request = Request::new("submit");
    let mut job = submission();
    job.id = "new-job".into();
    request.submission = Some(job);
    coordinator.handle(&request, 1).unwrap_err();
    assert_eq!(serde_json::to_value(&coordinator.state).unwrap(), before);
    let mut cancel = Request::new("cancel");
    cancel.id = Some("job-1".into());
    coordinator.handle(&cancel, 2).unwrap_err();
    assert_eq!(serde_json::to_value(&coordinator.state).unwrap(), before);
    db.execute_batch("DROP TRIGGER fail_save").unwrap();
    coordinator.handle(&request, 3).unwrap();
    coordinator.handle(&cancel, 4).unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Ended);
}

#[test]
fn targeted_decision_failure_restores_ledger_job_and_dirty_set() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator
        .state
        .ledger
        .observe_disk(vec![wrq_core::DiskSpace {
            filesystem: "disk".into(),
            free_bytes: 123,
            total_bytes: 456,
        }]);
    let ledger = coordinator.state.ledger.clone();
    let job = serde_json::to_value(&coordinator.state.jobs["job-1"]).unwrap();
    let dirty = coordinator.state.jobs.take_dirty();
    let mut cancel = Request::new("cancel");
    cancel.id = Some("job-1".into());
    cancel.lease = Some("wrong".into());
    coordinator.handle(&cancel, 1).unwrap_err();
    assert_eq!(coordinator.state.ledger, ledger);
    assert_eq!(
        serde_json::to_value(&coordinator.state.jobs["job-1"]).unwrap(),
        job
    );
    assert!(coordinator.state.jobs.take_dirty().is_empty());
    assert!(!dirty.is_empty());
    cancel.lease = None;
    coordinator.handle(&cancel, 2).unwrap();
}

#[test]
fn targeted_pool_save_failure_restores_queue_and_retries() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    let mut coordinator = Coordinator::open_pool(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(submission());
    coordinator.handle(&request, 1).unwrap();
    let before = serde_json::to_value(&coordinator.state).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_save BEFORE UPDATE ON state BEGIN SELECT RAISE(ABORT, 'fault'); END;",
    )
    .unwrap();
    let mut cancel = Request::new("cancel");
    cancel.id = Some("job-1".into());
    coordinator.handle(&cancel, 2).unwrap_err();
    assert_eq!(serde_json::to_value(&coordinator.state).unwrap(), before);
    db.execute_batch("DROP TRIGGER fail_save").unwrap();
    coordinator.handle(&cancel, 3).unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Ended);
}

#[test]
fn targeted_noop_submit_and_cancel_do_not_save() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    let mut cancel = Request::new("cancel");
    cancel.id = Some("job-1".into());
    coordinator.handle(&cancel, 1).unwrap();
    let mut submit = Request::new("submit");
    let mut job = submission();
    job.id = "duplicate".into();
    submit.submission = Some(job);
    coordinator.handle(&submit, 1).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_save BEFORE UPDATE ON state BEGIN SELECT RAISE(ABORT, 'fault'); END;",
    )
    .unwrap();
    crate::coordinator::TEST_STATE_SERIALIZATIONS.set(0);
    coordinator.handle(&cancel, 2).unwrap();
    coordinator.handle(&submit, 2).unwrap();
    assert_eq!(crate::coordinator::TEST_STATE_SERIALIZATIONS.get(), 0);
}

#[test]
fn client_capabilities_contract_matches_exec_response() {
    assert!(
        wrq_api::api::wrq::document()["paths"]["/api/v1/client/capabilities"]["get"].is_object()
    );
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut config = crate::store_tests::state().ledger.config().clone();
    config.tla.tlx_rev = Some("revision".into());
    config.tla.jar_version = Some("jars".into());
    let mut coordinator = Coordinator::open(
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
    let mut coordinator = Coordinator::open(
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
        crate::download::checksum(dir.path()).unwrap()
    );
    assert!(json["runner_version"].is_string());
    let generated: wrq_api::types::ClientVersion = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(generated).unwrap(), json);
}

#[test]
fn client_status_contract_matches_exec_response() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Coordinator::open(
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
    let mut coordinator = Coordinator::open(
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

#[test]
fn rerun_on_loss_survives_restart_without_exposing_it_to_legacy_toml_parsers() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let config = crate::store_tests::state().ledger.config().clone();
    let open = || {
        Coordinator::open(
            SqliteStore::open(&path).unwrap(),
            dir.path().into(),
            config.clone(),
            120_000,
        )
        .unwrap()
    };
    let mut coordinator = open();
    let mut declared = submission();
    declared.job_file.push_str("\nrerun_on_loss = true\n");
    let mut submit = Request::new("submit");
    submit.submission = Some(declared.clone());
    assert!(coordinator.handle(&submit, 0).unwrap().jobs[0].rerun_on_loss);
    drop(coordinator);
    let mut recovered = open();
    let saved = &recovered.state.jobs[&declared.id];
    assert!(saved.rerun_on_loss);
    assert!(!saved.job_file.contains("rerun_on_loss"));
    assert!(wrq_core::JobFile::parse(&saved.job_file).is_ok());
    assert!(recovered.handle(&submit, 1).unwrap().jobs[0].rerun_on_loss);
    declared.job_file = declared.job_file.replace("true", "false");
    submit.submission = Some(declared);
    let refused = recovered.handle(&submit, 2).unwrap_err();
    assert!(refused.to_string().contains("submission id already exists"));
}

#[test]
fn public_job_records_and_debug_keep_environment_values_private() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config.clone(),
        120_000,
    )
    .unwrap();
    let mut submit = Request::new("submit");
    let mut declaration = submission();
    declaration
        .job_file
        .push_str("\nenv={TOKEN='private-token'}\n");
    let original = declaration.job_file.clone();
    submit.submission = Some(declaration);
    let submitted = coordinator.handle(&submit, 0).unwrap();
    for reply in [
        submitted,
        coordinator.handle(&Request::new("status"), 1).unwrap(),
        coordinator.handle(&Request::new("ls"), 1).unwrap(),
    ] {
        assert_eq!(reply.jobs[0].job_file, "");
        assert!(!serde_json::to_string(&reply.jobs)
            .unwrap()
            .contains("private-token"));
        assert!(!format!("{reply:?}").contains("private-token"));
    }
    assert!(!format!("{submit:?}").contains("private-token"));
    assert!(!format!("{:?}", coordinator.state).contains("private-token"));
    drop(coordinator);
    let recovered = Coordinator::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    assert_eq!(recovered.state.jobs["job-1"].job_file, original);
    let parsed = wrq_core::JobFile::parse(&recovered.state.jobs["job-1"].job_file).unwrap();
    assert_eq!(
        parsed
            .job("gate")
            .unwrap()
            .env
            .values()
            .get("TOKEN")
            .unwrap(),
        "private-token"
    );
}

pub(crate) fn tla_submission() -> Submission {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::io::Write;
    let contents = wrq_core::TlaContents::new(
        vec![
            wrq_core::TlaFile {
                path: "model/Spec.tla".into(),
                bytes: b"---- MODULE Spec ----\n====".to_vec(),
            },
            wrq_core::TlaFile {
                path: "model/job.cfg".into(),
                bytes: b"\\* must fail Safety\nINVARIANT Safety".to_vec(),
            },
        ],
        wrq_core::TlaLimits::default(),
    )
    .unwrap();
    let id = wrq_core::tla_id(&wrq_core::tla_manifest("Spec", &contents, &[], "tlx abc"));
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&contents.tarball().unwrap()).unwrap();
    Submission {
        id,
        source: submission().source,
        job_file: "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into(),
        name: "model".into(),
        args: vec![],
        archive: STANDARD.encode(encoder.finish().unwrap()),
        lease: None,
        lease_window_ms: None,
        rerun_on_loss: false,
        critical: false,
        no_cache: false,
        tla: Some(wrq_core::TlaInput {
            configuration: "Spec.cfg".into(),
            size: None,
            identity: "tlx abc".into(),
        }),
        expect_source_sha256: None,
    }
}

/// A Quint submission of the holder model that expects `Safe` to fail.
pub(crate) fn quint_submission() -> Submission {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::io::Write;
    let text = "[jobs.model]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']\nmust_fail='Safe'";
    let file = wrq_core::JobFile::parse(text).unwrap();
    let job = file.quint("model").unwrap().unwrap();
    let contents = wrq_core::TlaContents::new(
        vec![wrq_core::TlaFile {
            path: "model/holder.qnt".into(),
            bytes: b"module holder {}".to_vec(),
        }],
        wrq_core::TlaLimits::default(),
    )
    .unwrap();
    let identity = "tlx abc; quint 8f5ca049111972f3cb64e7b4e5c18e71275b4dd3; apalache 0.62.4";
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&contents.tarball().unwrap()).unwrap();
    let mut submission = tla_submission();
    submission.id = wrq_core::tla_id(&wrq_core::tla_manifest(
        &job.module,
        &contents,
        &job.identity_options("holder.qnt"),
        identity,
    ));
    submission.job_file = text.into();
    submission.archive = STANDARD.encode(encoder.finish().unwrap());
    submission.tla.as_mut().unwrap().configuration = "holder.qnt".into();
    submission.tla.as_mut().unwrap().identity = identity.into();
    submission
}

#[test]
fn quint_submission_is_checked_and_admitted_with_its_expected_invariant() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='30s'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let submission = quint_submission();
    let submitted = coordinator.submit(&submission, 1).unwrap();
    assert_eq!(
        submitted.expectation,
        Some(wrq_core::Expectation::Fail("q_inv_Safe".into()))
    );
    let mut invalid = submission.clone();
    invalid.tla.as_mut().unwrap().identity = "wrong".into();
    assert!(coordinator
        .submit(&invalid, 2)
        .unwrap_err()
        .to_string()
        .contains("identity"));
    invalid = submission.clone();
    invalid.id = "different".into();
    assert!(coordinator
        .submit(&invalid, 2)
        .unwrap_err()
        .to_string()
        .contains("content id"));
    invalid = submission.clone();
    invalid.tla.as_mut().unwrap().configuration = "other.qnt".into();
    assert!(coordinator
        .submit(&invalid, 2)
        .unwrap_err()
        .to_string()
        .contains("model path"));
    invalid = submission.clone();
    invalid.args.push("extra".into());
    assert!(coordinator
        .submit(&invalid, 2)
        .unwrap_err()
        .to_string()
        .contains("arguments"));
    invalid = submission.clone();
    invalid.lease = Some("foreground".into());
    assert!(coordinator
        .submit(&invalid, 2)
        .unwrap_err()
        .to_string()
        .contains("submit and wait"));
}

#[test]
fn lease_wait_checks_worktree_but_plain_wait_is_open() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut job = crate::fixtures::container_submission("owned").unwrap();
    job.source.worktree = "/owner".into();
    job.lease = Some("lease".into());
    crate::fixtures::submit(&mut coordinator, job, 1).unwrap();
    let mut wait = Request::new("wait");
    wait.id = Some("owned".into());
    wait.worktree = Some("/other".into());
    wait.lease = Some("lease".into());
    let before = coordinator.lease_deadlines.deadline("owned", "lease");
    let error = coordinator.handle(&wait, 10).unwrap_err();
    assert_eq!(error.to_string(), "job owned belongs to worktree /owner");
    assert_eq!(
        crate::service::error_response(&error, wrq_core::PROTOCOL_VERSION).code,
        64
    );
    assert_eq!(
        coordinator.lease_deadlines.deadline("owned", "lease"),
        before
    );
    wait.lease = None;
    coordinator.handle(&wait, 10).unwrap();
    assert_eq!(
        coordinator.lease_deadlines.deadline("owned", "lease"),
        before
    );
    wait.lease = Some("lease".into());
    wait.worktree = Some("/owner".into());
    coordinator.handle(&wait, 20).unwrap();
    assert!(coordinator.lease_deadlines.deadline("owned", "lease") > before);
    wait.worktree = None;
    let prior = coordinator.lease_deadlines.deadline("owned", "lease");
    coordinator.handle(&wait, 30).unwrap();
    assert!(coordinator.lease_deadlines.deadline("owned", "lease") > prior);
}

#[test]
fn a_protocol_three_or_four_client_is_refused_and_told_to_update() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    for version in [3, 4] {
        let mut wait = Request::new("wait");
        wait.version = version;
        assert_eq!(
            coordinator.handle(&wait, 0).unwrap_err().to_string(),
            format!(
                "protocol mismatch: client {version}, coordinator 5; update the client to protocol 5"
            )
        );
    }
}

#[test]
fn paused_unexpected_and_oom_outcomes_reach_a_current_client() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 0).unwrap();
    coordinator.state.jobs.get_mut(&id).unwrap().phase = Phase::Ended;
    coordinator.state.jobs.get_mut(&id).unwrap().outcome = Some(Outcome::Unexpected);
    let mut wait = Request::new("wait");
    wait.id = Some(id.clone());
    let reply = coordinator.handle(&wait, 0).unwrap();
    assert_eq!(reply.version, wrq_core::PROTOCOL_VERSION);
    assert_eq!(reply.jobs[0].outcome, Some(Outcome::Unexpected));
    let capped = Outcome::Paused(wrq_runner::Pause::new(
        wrq_runner::PauseKind::Cap,
        "at its 300s cap",
    ));
    coordinator.state.jobs.get_mut(&id).unwrap().phase = Phase::Paused;
    coordinator.state.jobs.get_mut(&id).unwrap().outcome = Some(capped.clone());
    let reply = coordinator.handle(&wait, 0).unwrap();
    assert_eq!(reply.jobs[0].phase, Phase::Paused);
    assert_eq!(reply.jobs[0].outcome, Some(capped));
    coordinator.state.jobs.get_mut(&id).unwrap().outcome = Some(Outcome::Oom);
    let reply = coordinator.handle(&wait, 0).unwrap();
    assert_eq!(reply.jobs[0].phase, Phase::Paused);
    assert_eq!(reply.jobs[0].outcome, Some(Outcome::Oom));
}

#[test]
fn tla_submission_uses_size_identity_and_only_terminal_cache_results() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    let reply = coordinator.handle(&request, 0).unwrap();
    assert_eq!(reply.jobs[0].phase, Phase::Queued);
    assert_eq!(
        reply.jobs[0].expectation,
        Some(wrq_core::Expectation::Fail("Safety".into()))
    );
    let mut wait = Request::new("wait");
    wait.id = Some(id.clone());
    // Nothing blocks it: it waits only for the next admission.
    assert_eq!(
        coordinator.handle(&wait, 0).unwrap().progress,
        "queued, position 1; waiting for admission"
    );
    assert_eq!(
        coordinator.state.ledger.admit_next().unwrap().cpus,
        [0, 1, 2, 3]
    );
    coordinator.state.ledger.finish(&wrq_core::JobId::new(&id));
    for outcome in [Outcome::Passed, Outcome::Unexpected, Outcome::Failed(1)] {
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.phase = Phase::Ended;
        job.outcome = Some(outcome.clone());
        if outcome == Outcome::Passed {
            coordinator.store.save(&coordinator.state).unwrap();
            coordinator.state.jobs.remove(&id).unwrap();
        }
        request.submission.as_mut().unwrap().source.worktree = "/another".into();
        assert_eq!(
            coordinator.handle(&request, 1).unwrap().jobs[0].outcome,
            Some(outcome)
        );
        assert_eq!(coordinator.state.ledger.waiting_ids(), []);
        let mut list = Request::new("ls");
        list.worktree = Some("/another".into());
        let reply = coordinator.handle(&list, 1).unwrap();
        assert_eq!(reply.jobs.len(), 1);
        assert_eq!(reply.jobs[0].source.worktree, "/another");
    }
    for (index, outcome) in [
        Outcome::Timeout,
        Outcome::Cancelled,
        Outcome::Oom,
        Outcome::Error("host".into()),
    ]
    .into_iter()
    .enumerate()
    {
        coordinator.state.jobs.get_mut(&id).unwrap().outcome = Some(outcome);
        let reply = coordinator.handle(&request, 2).unwrap();
        assert_eq!(reply.jobs[0].phase, Phase::Queued);
        assert_eq!(reply.jobs[0].outcome, None);
        assert_eq!(
            reply.jobs[0].attempt_number,
            u64::try_from(index).unwrap() + 1
        );
        coordinator.cancel(&id, 2).unwrap();
    }
    request
        .submission
        .as_mut()
        .unwrap()
        .tla
        .as_mut()
        .unwrap()
        .identity = "tlx wrong".into();
    assert!(coordinator
        .handle(&request, 3)
        .unwrap_err()
        .to_string()
        .contains("identity"));
    request
        .submission
        .as_mut()
        .unwrap()
        .tla
        .as_mut()
        .unwrap()
        .identity = "tlx abc".into();
    request.submission.as_mut().unwrap().id = "wrong".into();
    assert!(coordinator
        .handle(&request, 3)
        .unwrap_err()
        .to_string()
        .contains("content id"));
}

#[test]
fn socket_ls_active_excludes_history_without_changing_ls() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::Duration;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let queued = coordinator.state.jobs.get("job-1").unwrap().clone();
    assert_eq!(queued.phase, Phase::Queued);
    for (id, phase) in [
        ("running", Phase::Running),
        ("stopping", Phase::Stopping),
        ("paused", Phase::Paused),
        ("ended", Phase::Ended),
    ] {
        let mut job = queued.clone();
        job.id = id.into();
        job.phase = phase;
        coordinator.state.jobs.insert(job.id.clone(), job);
    }
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
    let path = dir.path().join("active.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let _acceptor = crate::service::SocketAcceptor::with_snapshots(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
    );
    for (verb, expected) in [
        ("ls-active", &["job-1", "running", "stopping"][..]),
        ("ls", &["ended", "job-1", "paused", "running", "stopping"]),
    ] {
        let request = Request::new(verb);
        let mut socket = UnixStream::connect(&path).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        writeln!(
            socket,
            "{verb}\n{}",
            serde_json::to_string(&request).unwrap()
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(socket).read_line(&mut line).unwrap();
        let reply: crate::Response = serde_json::from_str(&line).unwrap();
        for response in [reply, coordinator.handle(&request, 100).unwrap()] {
            assert_eq!(response.code, 0, "{:?}", response.error);
            assert_eq!(
                response
                    .jobs
                    .iter()
                    .map(|job| job.id.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }
}

#[test]
fn socket_ls_snapshot_marks_waiting_host_and_byte_limits() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"; 9]));
    let mut second = coordinator.state.jobs["job-1"].clone();
    second.id = "job-2".into();
    second.submitted_ms += 1;
    coordinator.state.jobs.insert(second.id.clone(), second);
    let mut snapshot =
        crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "fixture");
    let reason = format!(
        "tests pool: actual room 4 of 16; {}; lent pool: actual room 2 of 12",
        "x".repeat(65_000)
    );
    let records: Vec<_> = (0..8)
        .map(|host| crate::ClientWaiting {
            host: host.to_string(),
            short: "needs 8".into(),
            full: reason.clone(),
            numbers: None,
            truncated: false,
        })
        .collect();
    for id in ["job-1", "job-2"] {
        snapshot.waiting.insert(id.into(), records.clone());
    }
    let response = crate::coordinator::snapshot_ls(&snapshot, &Request::new("ls")).unwrap();
    assert_eq!(response.jobs.len(), 2);
    assert_eq!(response.jobs[0].id, "job-1");
    let included = response.jobs[0].waiting.as_ref().unwrap();
    assert_eq!(included.len(), 8);
    assert!(included
        .iter()
        .all(|entry| entry.full == reason && !entry.truncated));
    assert!(
        response.jobs[0].waiting_truncated,
        "the ninth host was omitted"
    );
    assert!(
        response.jobs[1].waiting.is_none(),
        "the second record set exceeds the byte limit"
    );
    assert!(response.jobs[1].waiting_truncated);
    assert!(serde_json::to_vec(&response).unwrap().len() < 1_000_000);
}

#[test]
fn socket_ls_snapshot_matches_loop_mixed_scope_and_pool() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::Duration;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut second = coordinator.state.jobs.get("job-1").unwrap().clone();
    second.id = "job-2".into();
    second.name = "other".into();
    second.source.worktree = "/other".into();
    second.submitted_ms = 20;
    second.host = Some("0".into());
    second.references.push(crate::JobReference {
        source: crate::Source {
            worktree: "/a".into(),
            ..second.source.clone()
        },
        name: "reference".into(),
        submitted_ms: Some(50),
    });
    coordinator.state.jobs.insert(second.id.clone(), second);
    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
    coordinator.state.set_queue_hold(Some(wrq_core::QueueHold {
        since_ms: 9,
        reason: "held".into(),
    }));
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
    let snapshot = snapshots.lock().unwrap().snapshot.load_full().unwrap();
    let path = dir.path().join("ls.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::with_snapshots(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
    );
    for scope in [None, Some("/a"), Some("/other"), Some("/missing")] {
        for id in [None, Some("job-1"), Some("job-2"), Some("missing")] {
            let mut request = Request::new("ls");
            request.worktree = scope.map(str::to_owned);
            request.id = id.map(str::to_owned);
            let expected = coordinator.handle(&request, 100).unwrap();
            if scope == Some("/a") && id == Some("job-2") {
                assert_eq!(expected.jobs[0].name, "reference");
                assert_eq!(expected.jobs[0].source.worktree, "/a");
                assert_eq!(expected.jobs[0].host_state.as_deref(), Some("up"));
            }
            let mut actual = crate::coordinator::snapshot_ls(&snapshot, &request).unwrap();
            assert!(actual.snapshot_age_ms.take().is_some());
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(&expected).unwrap(),
                "{scope:?} {id:?}"
            );
            let mut socket = UnixStream::connect(&path).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            writeln!(socket, "ls\n{}", serde_json::to_string(&request).unwrap()).unwrap();
            let mut line = String::new();
            BufReader::new(socket).read_line(&mut line).unwrap();
            let mut actual: crate::Response = serde_json::from_str(&line).unwrap();
            assert!(actual.snapshot_age_ms.take().is_some());
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap(),
                "socket {scope:?} {id:?}"
            );
            acceptor.receive.try_recv().unwrap_err();
        }
    }
    let mut invalid = Request::new("ls");
    invalid.version = 0;
    let expected_error = coordinator.handle(&invalid, 100).unwrap_err().to_string();
    let mut socket = UnixStream::connect(&path).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    writeln!(socket, "ls\n{}", serde_json::to_string(&invalid).unwrap()).unwrap();
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).unwrap();
    let actual: crate::Response = serde_json::from_str(&line).unwrap();
    assert_eq!(actual.error.as_deref(), Some(expected_error.as_str()));
    assert_eq!(actual.code, 64);
    acceptor
        .stop(|_, _| panic!("unexpected forwarded request"))
        .unwrap();
}

#[test]
fn version_scope_idempotence_lease_and_queued_cancel() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let mut submit = Request::new("submit");
    submit.submission = Some(submission());
    let reply = coordinator.handle(&submit, 100).unwrap();
    assert_eq!(reply.jobs.len(), 1);
    assert!(!serde_json::to_string(&reply).unwrap().contains("secret"));
    assert_eq!(coordinator.handle(&submit, 200).unwrap().jobs.len(), 1);
    let mut list = Request::new("ls");
    list.worktree = Some("/b".into());
    assert!(coordinator.handle(&list, 200).unwrap().jobs.is_empty());
    list.worktree = None;
    assert_eq!(coordinator.handle(&list, 200).unwrap().jobs.len(), 1);
    let mut wait = Request::new("wait");
    wait.id = Some("job-1".into());
    wait.lease = Some("wrong".into());
    coordinator.handle(&wait, 300).unwrap_err();
    wait.lease = Some("secret".into());
    coordinator.handle(&wait, 300).unwrap();
    assert_eq!(coordinator.expired(120_299), [] as [std::string::String; 0]);
    assert_eq!(coordinator.expired(120_300), ["job-1"]);
    let mut cancel = Request::new("cancel");
    cancel.worktree = Some("/a".into());
    let reply = coordinator.handle(&cancel, 400).unwrap();
    assert_eq!(reply.jobs[0].outcome, Some(Outcome::Cancelled));
    assert_eq!(reply.jobs[0].phase, Phase::Ended);
    assert_eq!(
        coordinator.expired(u64::MAX),
        [] as [std::string::String; 0]
    );
    let mut old = Request::new("ls");
    old.version = 99;
    assert!(coordinator
        .handle(&old, 0)
        .unwrap_err()
        .to_string()
        .contains("update the coordinator"));
    old.version = 0;
    assert!(coordinator
        .handle(&old, 0)
        .unwrap_err()
        .to_string()
        .contains("update the client"));
    coordinator.handle(&Request::new("unknown"), 0).unwrap_err();
}

#[test]
fn observation_fault_retains_reservation_until_missing_attempt_is_known() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(submission());
    coordinator.handle(&request, 0).unwrap();
    coordinator.state.ledger.admit_all();
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = Phase::Running;
    let path = dir.path().join("attempts/job-1");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("state.json"), "existing attempt").unwrap();
    coordinator
        .observed("job-1", Err(anyhow::anyhow!("Docker unavailable")), false)
        .unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 1);
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Running);
    std::fs::remove_file(path.join("state.json")).unwrap();
    coordinator
        .observed("job-1", Err(anyhow::anyhow!("attempt missing")), true)
        .unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 0);
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Ended);
}

#[test]
fn input_retention_keeps_shared_queued_sources() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    coordinator.retain_archives().unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(submission());
    coordinator.handle(&request, 0).unwrap();
    request.submission.as_mut().unwrap().id = "job-2".into();
    coordinator.handle(&request, 1).unwrap();
    let tree = coordinator.state.jobs["job-1"].tree.clone();
    crate::input_retention_tests::age_archive(&tree);
    coordinator.cancel("job-1", 2).unwrap();
    coordinator.retain_archives().unwrap();
    assert!(tree.exists());
    coordinator.cancel("job-2", 3).unwrap();
    coordinator.retain_archives().unwrap();
    assert!(!tree.exists());
    assert!(!tree.with_extension("tar.gz").exists());
}

#[test]
fn rejected_submit_and_failed_commit_leave_queue_unchanged() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(submission());
    request.submission.as_mut().unwrap().archive = "invalid".into();
    coordinator.handle(&request, 0).unwrap_err();
    assert_eq!(coordinator.state.ledger.waiting_ids(), []);
    request.submission = Some(submission());
    coordinator.handle(&request, 0).unwrap();
    rusqlite::Connection::open(&path).unwrap().execute_batch("CREATE TRIGGER refuse_update BEFORE UPDATE ON state BEGIN SELECT RAISE(ABORT,'test fault'); END;").unwrap();
    request.submission.as_mut().unwrap().id = "job-2".into();
    coordinator.handle(&request, 1).unwrap_err();
    assert_eq!(coordinator.state.jobs.len(), 1);
    assert_eq!(coordinator.state.ledger.waiting_ids().len(), 1);
}

/// ruex's `test` entry: 8 CPUs and 8 GiB, and two sidecars with caps of 2 CPUs and 3 GiB.
const SIDECAR_CAPS_JOB: &str = "[jobs.test]\nkind='container'\ncpus=8\nmemory='8g'\ntimeout='5m'\ncompose='compose.yml'\nservice='job'\n[jobs.test.sidecars.db]\ncpus=2\nmemory='3g'\n[jobs.test.sidecars.ch]\ncpus=2\nmemory='3g'\n";

#[test]
fn a_job_with_sidecar_caps_reserves_its_own_quota_once() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1,2,3,4,5,6,7,8,9,10,11]\n[memory]\ntotal='32GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let mut submission = submission();
    submission.name = "test".into();
    submission.job_file = SIDECAR_CAPS_JOB.into();
    submission.archive = crate::archive_tests::archive_files(&[(
        "compose.yml",
        "services: {job: {depends_on: [db, ch]}, db: {}, ch: {}}",
    )]);
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    coordinator.handle(&request, 0).unwrap();
    let admitted = coordinator.state.ledger.admit_all();
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].tests_pool.as_ref().unwrap().cpus, 8);
    assert_eq!(admitted[0].memory_mib, 8192);
}

/// The ledger holds the newest `ENDED_KEPT` ended container jobs and drops the rest at a save, but
/// never an ended model check (its id is its content, its result the cache), a running job or a
/// paused one. A start with a longer ledger drops them and saves.
#[test]
fn the_ledger_keeps_the_newest_ended_container_jobs_and_every_model_check() {
    use crate::model::ENDED_KEPT;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let template = coordinator.state.jobs["job-1"].clone();
    let put = |coordinator: &mut Coordinator<SqliteStore>, id: String, phase, ended: u64| {
        let mut job = template.clone();
        job.id.clone_from(&id);
        job.phase = phase;
        job.ended_ms = Some(ended);
        coordinator.state.jobs.insert(id, job);
    };
    for number in 0..ENDED_KEPT as u64 + 10 {
        put(
            &mut coordinator,
            format!("c-{number}"),
            wrq_runner::Phase::Ended,
            number + 1,
        );
    }
    put(
        &mut coordinator,
        "paused".into(),
        wrq_runner::Phase::Paused,
        0,
    );
    put(
        &mut coordinator,
        "model".into(),
        wrq_runner::Phase::Ended,
        0,
    );
    coordinator.state.jobs.get_mut("model").unwrap().tla = Some(wrq_core::TlaInput {
        configuration: "M.cfg".into(),
        size: None,
        identity: "tlc".into(),
    });
    coordinator.store.save(&coordinator.state).unwrap();
    drop(coordinator);
    // A start drops the surplus and says it has something to save.
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let ended_count = coordinator
        .state
        .jobs
        .values()
        .filter(|job| job.phase == wrq_runner::Phase::Ended)
        .count();
    assert_eq!(ended_count, crate::store::MAX_IN_MEMORY_ENDED);
    for stays in ["paused", "job-1"] {
        assert!(coordinator.state.jobs.contains_key(stays), "{stays}");
    }
    // Older ended jobs remain queryable from SQLite even when evicted from RAM.
    assert!(coordinator.job_by_id("c-0").unwrap().is_some());
    // Saving a new ended job evicts the oldest from RAM without deleting it from SQLite.
    put_ended(&mut coordinator, "late", 99_999);
    coordinator.save_when_due(true, 1).unwrap();
    let ended_after = coordinator
        .state
        .jobs
        .values()
        .filter(|job| job.phase == wrq_runner::Phase::Ended)
        .count();
    assert_eq!(ended_after, crate::store::MAX_IN_MEMORY_ENDED);
    assert!(coordinator.state.jobs.contains_key("late"));
    assert!(coordinator.job_by_id("c-0").unwrap().is_some());
}

fn put_ended(coordinator: &mut Coordinator<SqliteStore>, id: &str, ended: u64) {
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.id = id.into();
    job.phase = wrq_runner::Phase::Ended;
    job.ended_ms = Some(ended);
    coordinator.state.jobs.insert(id.into(), job);
}

#[test]
fn observed_samples_keep_the_attempt_host() {
    use crate::sample_store::{ContainerId, SampleStore};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.host = "pve".into();
    attempt.usage.samples.push(wrq_runner::WireSample {
        container_id: "container".into(),
        ts_ms: 100,
        pool: Some("lent".into()),
        ..Default::default()
    });
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
    let rows = store
        .read(
            &ContainerId {
                job_id: "job-1".into(),
                container_id: "container".into(),
            },
            0,
            200,
        )
        .unwrap();
    assert_eq!(rows[0].host.as_deref(), Some("pve"));
    assert_eq!(rows[0].pool.as_deref(), Some("lent"));
}

#[test]
fn settled_written_bytes_survive_store_and_restart() {
    for expected in [None, Some(0), Some(123)] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
        let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
        attempt.phase = Phase::Ended;
        attempt.cleaned = true;
        attempt.outcome = Some(Outcome::Passed);
        attempt.written_bytes = expected;
        coordinator.observed("job-1", Ok(attempt), false).unwrap();
        let job = &coordinator.state.jobs["job-1"];
        let json = serde_json::to_value(job).unwrap();
        assert_eq!(
            json.get("written_bytes")
                .and_then(serde_json::Value::as_u64),
            expected
        );
        coordinator.store.save(&coordinator.state).unwrap();
        drop(coordinator);
        let reopened = Coordinator::open(
            SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
            dir.path().into(),
            crate::store_tests::state().ledger.config().clone(),
            120_000,
        )
        .unwrap();
        let json = serde_json::to_value(&reopened.state.jobs["job-1"]).unwrap();
        assert_eq!(
            json.get("written_bytes")
                .and_then(serde_json::Value::as_u64),
            expected
        );
    }
}

fn figures_from_stopped_sampled_attempt(
    regular_samples: usize,
    cancel: bool,
) -> crate::run_figures::RunFigures {
    use crate::sample_store::SampleStore;
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let tree = dir.path().join("tree");
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: ['sleep', '300']\n",
    )
    .unwrap();
    let declaration = "[jobs.gate]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='300s'\ncompose='compose.yml'\nservice='job'\n";
    let file = wrq_core::JobFile::parse(declaration).unwrap();
    let runner = wrq_runner::Runner::new(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig {
            stop_grace: std::time::Duration::ZERO,
            ..wrq_runner::RunnerConfig::default()
        },
    )
    .unwrap();
    let mut attempt = runner
        .start(wrq_runner::RunRequest {
            id: "job-1",
            tree: &tree,
            job: file.job("gate").unwrap(),
            cpu_ids: &[],
            args: &[],
            project: "test",
            worktree: "/a",
            owner: None,
            tests_pool: Some(&wrq_core::TestsShare {
                ids: vec![0, 1],
                cpus: 1,
                lent: true,
            }),
        })
        .unwrap();
    assert_eq!(attempt.phase, Phase::Running);
    let container = format!("{}-job-1", attempt.project_name);
    fake.set_memory_use(&container, 2 << 20);
    fake.set_cpu_usec(&container, 1_000_000);
    for _ in 0..regular_samples {
        runner.sample_stats();
    }
    wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(10));
    fake.set_memory_use(&container, 9 << 20);
    fake.set_cpu_usec(&container, 2_000_000);
    runner.sample_stats();
    let mut ended = if cancel {
        assert_eq!(runner.poll("job-1").unwrap().phase, Phase::Running);
        runner.cancel("job-1").unwrap()
    } else {
        attempt.stop_reason = Some(Outcome::Timeout);
        runner.save_attempt(&attempt).unwrap();
        runner.poll("job-1").unwrap()
    };
    assert_eq!(ended.phase, Phase::Ended);
    assert_eq!(
        ended.outcome,
        Some(if cancel {
            Outcome::Cancelled
        } else {
            Outcome::Timeout
        })
    );
    ended.usage.samples = runner.take_samples("job-1");
    assert!(ended.usage.samples.iter().any(|sample| sample.final_sample
        && sample.memory_max == Some(9 << 20)
        && sample.pool.as_deref() == Some("lent")));
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.observed("job-1", Ok(ended), false).unwrap();
    let figures = coordinator
        .samples
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .attempt_figures("job-1", 0)
        .unwrap()
        .expect("the stopped attempt has figures");
    figures
}

#[test]
fn pending_quota_removal_does_not_hold_the_grant() {
    use std::{fs, os::unix::net::UnixListener};
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let id = "job-1";
    coordinator.state.ledger.admit_all();
    assert_eq!(coordinator.state.ledger.running().len(), 1);
    coordinator.state.jobs.get_mut(id).unwrap().phase = Phase::Running;
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let mut ended = crate::pool_service_tests::ended_attempt();
    ended.id = id.into();
    ended.host.clone_from(&runner.config().host);
    ended.cleaned = false;
    let attempt_dir = runner.directory(id);
    fs::create_dir(&attempt_dir).unwrap();
    fs::write(
        attempt_dir.join("state.json"),
        serde_json::to_vec(&ended).unwrap(),
    )
    .unwrap();
    let socket = dir.path().join("engine.sock");
    let helper = UnixListener::bind(&socket).unwrap();
    std::env::set_var("WRQ_CONTAINER_SOCKET", &socket);
    let pod = format!(
        "wrqquota{:x}",
        <sha2::Sha256 as sha2::Digest>::digest(format!("{}/{id}", runner.instance()))
    );
    let marker = attempt_dir.join("cpu-quota-slice");
    fs::write(&marker, format!("{pod}\n/user.slice/{pod}.slice")).unwrap();
    let container = fake.docker(&[
        "create",
        "--label",
        &format!("wrq.runner={}", runner.instance()),
        "--label",
        "wrq.job=job-1",
        "--label",
        &format!("wrq.host={}", ended.host),
        "alpine:3.20",
        "true",
    ]);
    assert_eq!(container.code, 0);
    let helper = std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        for (status, body) in [
            ("500 Internal Server Error", "busy"),
            ("204 No Content", ""),
        ] {
            let (mut client, _) = helper.accept().unwrap();
            let mut reader = BufReader::new(client.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(
                line.starts_with(&format!("DELETE /v5.0.0/libpod/pods/{pod}?force=true ")),
                "{line}"
            );
            loop {
                let mut hdr = String::new();
                reader.read_line(&mut hdr).unwrap();
                if hdr == "\r\n" || hdr.is_empty() {
                    break;
                }
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            client.write_all(reply.as_bytes()).unwrap();
        }
    });
    // Container cleanup must be enough for the coordinator to settle and release capacity.
    let result = runner.poll(id).unwrap();
    assert!(
        result.cleaned,
        "pod removal must not hold container cleanup pending"
    );
    coordinator.observed(id, Ok(result), false).unwrap();
    assert_eq!(coordinator.state.jobs[id].phase, Phase::Ended);
    assert_eq!(coordinator.state.ledger.running(), []);
    let calls = fake.calls();
    assert!(calls.iter().any(|call| call.starts_with("list_containers")));

    runner.reap_cpu_quotas(); // Busy: pod removal returned 500.
    assert!(marker.is_file());
    assert_eq!(fake.calls(), calls);
    assert!(runner
        .prune_attempt(id, u64::MAX, || true)
        .unwrap()
        .is_none());

    // Recovery picks up the saved marker and an already-cleaned attempt needs no inventory.
    drop(runner);
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    assert!(runner.poll(id).unwrap().cleaned);
    runner.reap_cpu_quotas();
    assert!(!marker.exists());
    assert_eq!(fake.calls(), calls);
    helper.join().unwrap();
    std::env::remove_var("WRQ_CONTAINER_SOCKET");
}

#[test]
fn a_short_stopped_attempt_keeps_its_only_sample_in_figures() {
    let figures = figures_from_stopped_sampled_attempt(0, false);
    assert_eq!(figures.memory_peak, 9 << 20);
}

#[test]
fn a_longer_stopped_attempt_includes_its_last_reading_in_figures() {
    let figures = figures_from_stopped_sampled_attempt(5, false);
    assert_eq!(figures.memory_peak, 9 << 20);
}

#[test]
fn a_cancelled_attempt_keeps_its_last_sample_in_figures() {
    let figures = figures_from_stopped_sampled_attempt(0, true);
    assert_eq!(figures.memory_peak, 9 << 20);
}

#[test]
fn settled_attempt_figures_survive_restart_and_duplicate_observation() {
    use crate::sample_store::SampleStore;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.overload_freeze.total_ms = 2000;
    attempt.started_ms = 1_000;
    attempt.ended_ms = Some(11_000);
    attempt.phase = Phase::Ended;
    attempt.cleaned = true;
    attempt.outcome = Some(Outcome::Passed);
    attempt.usage.samples.push(wrq_runner::WireSample {
        container_id: "main".into(),
        job_id: "job-1".into(),
        service: None,
        kind: None,
        pool: None,
        ts_ms: 8000,
        cpu_usage: 1700,
        memory_usage: 42,
        usage_usec: None,
        throttled_usec: Some(10),
        host_cpu_pressure: vec![
            wrq_runner::HostPressureSegment {
                start_ms: 1000,
                end_ms: 4000,
                share_ppm: 100_000,
            },
            wrq_runner::HostPressureSegment {
                start_ms: 5000,
                end_ms: 7000,
                share_ppm: 200_000,
            },
        ],
        memory_peak: Some(50),
        final_sample: true,
        ..Default::default()
    });
    coordinator
        .observed("job-1", Ok(attempt.clone()), false)
        .unwrap();
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    drop(coordinator);
    let store =
        crate::sample_store::SqliteSampleStore::open(&dir.path().join("samples.sqlite")).unwrap();
    let figures = store.attempt_figures("job-1", 0).unwrap().unwrap();
    assert_eq!(figures.cpu_mean, 1.7);
    assert_eq!(figures.memory_peak, 50);
    assert_eq!(figures.throttled_usec, 10);
    assert_eq!(figures.frozen_usec, 2_000_000);
    assert_eq!(figures.contended_share, None);
}

#[test]
fn pool_load_settles_contention_without_container_pressure() {
    use crate::sample_store::SampleStore;
    for (tests_load, expected, malformed) in [
        ([35.0, 35.0], 0.0, false),
        ([35.0, 95.0], 0.5, false),
        ([35.0, 35.0], 0.5, true),
    ] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut c = crate::fixtures::basic(dir.path()).unwrap();
        c.state.ledger.reload(wrq_core::HostConfig::parse(
            "[admit_by_history]\ncontention_host_pct=1\n[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
        ).unwrap());
        let admission = c.state.ledger.admit_all().remove(0);
        c.state
            .jobs
            .get_mut("job-1")
            .unwrap()
            .record_admission(&admission, None, None);
        let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
        attempt.started_ms = 1_000;
        attempt.ended_ms = Some(11_000);
        attempt.phase = Phase::Ended;
        attempt.cleaned = true;
        attempt.outcome = Some(Outcome::Passed);
        attempt.usage.samples.push(wrq_runner::WireSample {
            container_id: "main".into(),
            job_id: "job-1".into(),
            ts_ms: 11_000,
            cpu_usage: 1000,
            host_cpu_pressure: vec![wrq_runner::HostPressureSegment {
                start_ms: 1_000,
                end_ms: 11_000,
                share_ppm: 400_000,
            }],
            ..Default::default()
        });
        for (ts, avg10) in [6_000, 11_000].into_iter().zip(tests_load) {
            c.state.ledger.cpu_loads = Some((ts, [(0, [avg10, 35.0]), (1, [avg10, 35.0])].into()));
            let snapshot = crate::allocation_snapshot::capture(&c.state, &attempt.host, ts);
            c.samples
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .record_allocation(&snapshot[0])
                .unwrap();
        }
        if malformed {
            rusqlite::Connection::open(dir.path().join("samples.sqlite"))
                .unwrap()
                .execute(
                    "UPDATE allocation_samples SET pool_loads = 'invalid' WHERE scope = 'host'",
                    [],
                )
                .unwrap();
            attempt.usage.samples[0].cpu_pressure_usec = Some(1_000_000);
            attempt.usage.samples.push(wrq_runner::WireSample {
                ts_ms: 6_000,
                cpu_pressure_usec: Some(0),
                ..attempt.usage.samples[0].clone()
            });
        }
        c.observed("job-1", Ok(attempt), false).unwrap();
        let found = c
            .samples
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .attempt_figures("job-1", 0)
            .unwrap()
            .unwrap();
        assert_eq!(found.contended_share, Some(expected));
    }
}

#[test]
fn overload_freeze_settles_duration_without_samples() {
    use crate::sample_store::SampleStore;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = crate::fixtures::basic(dir.path()).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.phase = Phase::Ended;
    attempt.outcome = Some(Outcome::Passed);
    attempt.ended_ms = Some(11_000);
    attempt.cleaned = true;
    attempt.overload_freeze.total_ms = 2000;
    c.observed("job-1", Ok(attempt), false).unwrap();
    let input = crate::http_figures::Input::new(&c.state.jobs["job-1"]);
    drop(c);
    let store =
        crate::sample_store::SqliteSampleStore::open(&dir.path().join("samples.sqlite")).unwrap();
    let result = crate::http_figures::query(&store, &input, 12_000).unwrap();
    assert_eq!(result["attempts"][0]["frozen_usec"], 2_000_000);
    assert!(result["attempts"][0]["figures"].is_null());
    assert!(store.attempt_figures("job-1", 0).unwrap().is_none());
}

#[test]
fn figures_store_failure_does_not_block_job_settlement() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("samples.sqlite")).unwrap();
    db.execute("DROP TABLE run_figures", []).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.phase = Phase::Ended;
    attempt.cleaned = true;
    attempt.outcome = Some(Outcome::Passed);
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Ended);
}

#[test]
fn container_duration_is_recorded_once_when_observation_settles() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.started_ms = 1_000;
    attempt.ended_ms = Some(11_000);
    attempt.phase = Phase::Ended;
    attempt.cleaned = true;
    attempt.outcome = Some(Outcome::Passed);
    coordinator
        .observed("job-1", Ok(attempt.clone()), false)
        .unwrap();
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    assert_eq!(
        coordinator.state.recent_durations("gate"),
        [std::time::Duration::from_secs(10)]
    );
    assert_eq!(
        coordinator
            .store
            .load()
            .unwrap()
            .unwrap()
            .recent_durations("gate"),
        [std::time::Duration::from_secs(10)]
    );
}

#[test]
fn observation_counts_only_the_current_attempt_log() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .attempt_number = 1;
    let attempt = crate::level_facts_tests::attempt_after("job-1-1", 0, &[]);
    let mut value = serde_json::to_value(attempt).unwrap();
    value["phase"] = serde_json::json!("Running");
    value["log"] = serde_json::json!([
        {"sequence":1,"newline":true,"timestamp_ms":0,"service":"job","stream":"Stdout","text":"one"},
        {"sequence":3,"newline":true,"timestamp_ms":0,"service":"job","stream":"Stdout","text":"three"}
    ]);
    value["next_log_sequence"] = serde_json::json!(3);
    value["truncated_lines"] = serde_json::json!(0);
    coordinator
        .observed("job-1", Ok(serde_json::from_value(value).unwrap()), false)
        .unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].attempt_lines, Some(3));
}

/// An attempt's lines are counted once, as it ends and at a start that finds an ended job without
/// the count.
#[test]
fn the_lines_of_an_ended_attempt_are_counted_as_it_ends_and_at_a_start() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    crate::fixtures::long_log(dir.path(), "Ended", 50).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.phase = Phase::Running;
    coordinator
        .observed("job-1", Ok(attempt.clone()), false)
        .unwrap();
    assert_eq!(
        coordinator.state.jobs["job-1"]
            .attempt
            .as_ref()
            .unwrap()
            .log_lines,
        None
    );
    attempt.phase = Phase::Ended;
    attempt.cleaned = true;
    attempt.outcome = Some(Outcome::Passed);
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    let lines = |coordinator: &Coordinator<SqliteStore>| {
        coordinator.state.jobs["job-1"]
            .attempt
            .as_ref()
            .unwrap()
            .log_lines
    };
    assert_eq!(lines(&coordinator), Some(50));
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .attempt
        .as_mut()
        .unwrap()
        .log_lines = None;
    coordinator.store.save(&coordinator.state).unwrap();
    drop(coordinator);
    let reopened = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    assert_eq!(lines(&reopened), Some(50));
    assert!(reopened.unsaved);
}

#[test]
fn critical_submission_is_checked_on_arrival() {
    let dir = tempfile::tempdir().unwrap();
    let config = wrq_core::HostConfig::parse(
        "
[cpus]
general = [0, 1]
tla = [2, 3]
[memory]
total = \"16GiB\"
reserve = \"2GiB\"
[critical]
projects = [\"wrq\"]
owners = [\"sergey\"]
",
    )
    .unwrap();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();

    // Unauthorized project is rejected immediately on arrival.
    let mut denied = crate::fixtures::container_submission("crit-denied").unwrap();
    denied.critical = true;
    denied.source.project = "other".into();
    denied.source.owner = Some("sergey".into());
    let err = coordinator.submit(&denied, 0).unwrap_err().to_string();
    assert!(err.contains("critical jobs are not permitted"), "{err}");

    // Unauthorized owner is rejected immediately on arrival.
    let mut wrong_owner = crate::fixtures::container_submission("crit-owner").unwrap();
    wrong_owner.critical = true;
    wrong_owner.source.project = "wrq".into();
    wrong_owner.source.owner = Some("someone-else".into());
    assert!(coordinator.submit(&wrong_owner, 0).is_err());

    // Allowed project + owner succeeds and persists `critical = true`.
    let mut allowed = crate::fixtures::container_submission("crit-ok").unwrap();
    allowed.critical = true;
    allowed.source.project = "wrq".into();
    allowed.source.owner = Some("sergey".into());
    let job = coordinator.submit(&allowed, 0).unwrap();
    assert!(job.critical);

    // Pool coordinator checks configured pool hosts' critical allowlist too.
    let pool_dir = tempfile::tempdir().unwrap();
    let host_cfg = wrq_core::HostConfig::parse(
        "[cpus]\ngeneral = [0, 1]\ntla = [2, 3]\n[memory]\ntotal = \"16GiB\"\nreserve = \"2GiB\"\n[critical]\nprojects = [\"wrq\"]\n",
    )
    .unwrap();
    let pool = wrq_core::Pool::new(
        vec![wrq_core::PoolHost {
            name: "a".into(),
            context: "a".into(),
            container: "wrq-runner".into(),
            platform: "linux/amd64".into(),
            kinds: vec![wrq_core::JobKind::Container],
            accept: None,
            ledger: wrq_core::Ledger::new(host_cfg),
            volumes: std::collections::BTreeSet::new(),
            available: true,
        }],
        100,
    )
    .unwrap();
    let mut pool_coord = Coordinator::open_pool(
        SqliteStore::open(&pool_dir.path().join("state.sqlite")).unwrap(),
        pool_dir.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    let pool_job = pool_coord.submit(&allowed, 0).unwrap();
    assert!(pool_job.critical);
}

#[test]
fn http_logs_source_clone_rewind_and_db_omitted_markers() {
    let dir = tempfile::tempdir().unwrap();
    let attempts = dir.path().join("attempts");
    std::fs::create_dir_all(&attempts).unwrap();
    let db = wrq_runner::SqliteAttemptDb::open(&attempts).unwrap();
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = "db-log".into();
    let lines = vec![wrq_runner::LogLine {
        sequence: 3,
        newline: true,
        timestamp_ms: 10,
        service: "job".into(),
        stream: wrq_runner::Stream::Stdout,
        text: "hello".into(),
    }];
    wrq_runner::AttemptStore::save_attempt(&db, &attempt, 10).unwrap();
    wrq_runner::AttemptLogStore::save_logs(
        &db,
        "db-log",
        wrq_runner::AttemptLogMeta {
            ended: true,
            next_log_sequence: 5,
            omitted: 2,
        },
        &lines,
    )
    .unwrap();
    let mut db_source = crate::http_logs::open(dir.path(), "db-log")
        .unwrap()
        .unwrap();
    let cloned = db_source.try_clone().unwrap();
    db_source.rewind().unwrap();
    let mut seen = Vec::new();
    let facts = crate::http_logs::scan_reusing(cloned, |_, line| {
        seen.push(line.text.clone());
        Ok(())
    })
    .unwrap();
    assert_eq!(facts.total, 3);
    assert!(seen[0].contains("omitted"));
    assert_eq!(seen[1], "hello");
    assert!(seen[2].contains("omitted"));

    // Legacy file source clone + rewind.
    std::fs::create_dir_all(attempts.join("file-log")).unwrap();
    std::fs::write(
        attempts.join("file-log/state.json"),
        serde_json::to_vec(&attempt).unwrap(),
    )
    .unwrap();
    let mut file_source = crate::http_logs::open(dir.path(), "file-log")
        .unwrap()
        .unwrap();
    let _cloned_file = file_source.try_clone().unwrap();
    file_source.rewind().unwrap();

    // Cover pool-level critical allowlist check in Coordinator::check_critical_allowed.
    let pdir = tempfile::tempdir().unwrap();
    let cfg = wrq_core::HostConfig::parse(
        "[cpus]\ntla = []\ngeneral = [0, 1, 2, 3]\n[memory]\ntotal = \"8GiB\"\nreserve = \"1GiB\"\n[critical]\nprojects = [\"test\"]\n",
    )
    .unwrap();
    let pool = wrq_core::Pool::new(
        vec![wrq_core::PoolHost {
            name: "a".into(),
            context: "a".into(),
            container: "wrq-runner".into(),
            platform: "linux/amd64".into(),
            kinds: vec![wrq_core::JobKind::Container],
            accept: None,
            ledger: wrq_core::Ledger::new(cfg),
            volumes: std::collections::BTreeSet::new(),
            available: true,
        }],
        100,
    )
    .unwrap();
    let mut pc = Coordinator::open_pool(
        SqliteStore::open(&pdir.path().join("state.sqlite")).unwrap(),
        pdir.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    let mut crit = crate::fixtures::container_submission("crit-pool").unwrap();
    crit.critical = true;
    pc.submit(&crit, 1_000).unwrap();
    let mut denied = crate::fixtures::container_submission("crit-denied").unwrap();
    denied.critical = true;
    denied.source.project = "other".into();
    assert!(pc.submit(&denied, 1_000).is_err());
}

#[test]
fn tla_extra_files_exit65_and_unseeded_simulate_cache_rules() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::io::Write;
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[0,1,2,3]\ngeneral=[4,5]\n[memory]\ntotal='32GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\njar_version='1.8'\n",
    )
    .unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coord = Coordinator::open(store, dir.path().join("root"), cfg, 30_000).unwrap();

    // 1. TLA job with extra_files + unseeded simulate is accepted when extra_file is present.
    let job_file = "[jobs.sim]\nkind='tla'\nspec='Spec'\nengine='tlc'\ncfgs=['Spec.cfg']\nextra_files=['traces/t1.ndjson']\nsimulate={ depth=20, num=100 }\n";
    let parsed = wrq_core::JobFile::parse(job_file).unwrap();
    let tla_job = parsed.tla("sim").unwrap().unwrap();
    let resolved = tla_job.cfgs[0].resolved_settings(tla_job);
    let opts = resolved.identity_options(&tla_job.tlc_opts);
    let contents = wrq_core::TlaContents::new(
        vec![
            wrq_core::TlaFile {
                path: "model/Spec.tla".into(),
                bytes: b"---- MODULE Spec ----\n====\n".to_vec(),
            },
            wrq_core::TlaFile {
                path: "model/job.cfg".into(),
                bytes: b"INIT Init\n".to_vec(),
            },
            wrq_core::TlaFile {
                path: "model/traces/t1.ndjson".into(),
                bytes: b"{}\n".to_vec(),
            },
        ],
        wrq_core::TlaLimits::default(),
    )
    .unwrap();
    let id = wrq_core::tla_id(&wrq_core::tla_manifest("Spec", &contents, &opts, "tlc 1.8"));
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(&contents.tarball().unwrap()).unwrap();
    let sub = Submission {
        id: id.clone(),
        source: submission().source,
        job_file: job_file.into(),
        name: "sim".into(),
        args: vec![],
        archive: STANDARD.encode(enc.finish().unwrap()),
        lease: None,
        lease_window_ms: None,
        rerun_on_loss: false,
        critical: false,
        no_cache: false,
        tla: Some(wrq_core::TlaInput {
            configuration: "Spec.cfg".into(),
            size: None,
            identity: "tlc 1.8".into(),
        }),
        expect_source_sha256: None,
    };
    let job = coord.submit(&sub, 1_000).unwrap();
    assert_eq!(job.id, id);
    assert_eq!(job.phase, Phase::Queued);

    // Mark Ended + Passed (and remove from ledger as a finished attempt): unseeded simulate MUST NOT be reused.
    let _ = coord.cancel(&id, 1_500).unwrap();
    let entry = coord.state.jobs.get_mut(&id).unwrap();
    entry.phase = Phase::Ended;
    entry.outcome = Some(Outcome::Passed);
    let job2 = coord.submit(&sub, 2_000).unwrap();
    assert_eq!(
        job2.phase,
        Phase::Queued,
        "unseeded simulate must not reuse Ended cache"
    );

    // 2. Outcome::Failed(65) on ordinary TLA job MUST NOT be reused from cache.
    let sub2 = tla_submission();
    let id2 = sub2.id.clone();
    let _ = coord.submit(&sub2, 3_000).unwrap();
    let _ = coord.cancel(&id2, 3_500).unwrap();
    let entry2 = coord.state.jobs.get_mut(&id2).unwrap();
    entry2.phase = Phase::Ended;
    entry2.outcome = Some(Outcome::Failed(wrq_runner::TLA_PARSE_ERROR_EXIT));
    let job_parse = coord.submit(&sub2, 4_000).unwrap();
    assert_eq!(
        job_parse.phase,
        Phase::Queued,
        "exit 65 parse error must not be cached"
    );
}

#[test]
fn submission_no_cache_bypasses_ended_tla_cache() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[0,1,2,3]\ngeneral=[4,5]\n[memory]\ntotal='32GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n",
    )
    .unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coord = Coordinator::open(store, dir.path().join("root"), cfg, 30_000).unwrap();

    let mut sub = tla_submission();
    let id = sub.id.clone();
    let _ = coord.submit(&sub, 1_000).unwrap();

    // While still live (Queued), even no_cache = true reuses the live job.
    sub.no_cache = true;
    let live = coord.submit(&sub, 1_200).unwrap();
    assert_eq!(live.phase, Phase::Queued);
    assert_eq!(live.attempt_number, 0);

    sub.no_cache = false;
    let _ = coord.cancel(&id, 1_500).unwrap();
    let entry = coord.state.jobs.get_mut(&id).unwrap();
    entry.phase = Phase::Ended;
    entry.outcome = Some(Outcome::Passed);

    // Without no_cache, returns cached Ended job.
    let cached = coord.submit(&sub, 2_000).unwrap();
    assert_eq!(cached.phase, Phase::Ended);

    // With no_cache = true, starts a fresh Queued attempt.
    sub.no_cache = true;
    let fresh = coord.submit(&sub, 3_000).unwrap();
    assert_eq!(fresh.phase, Phase::Queued);

    // Non-container submissions carrying expect_source_sha256 are rejected before cache reuse.
    sub.no_cache = false;
    sub.expect_source_sha256 = Some(format!("sha256:{}", "a".repeat(64)));
    let err = coord.submit(&sub, 4_000).unwrap_err().to_string();
    assert!(err.contains("uploaded container jobs"), "{err}");
}
