#[test]
fn claimed_start_checks_acceptance_evidence_without_maintenance() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (job, _) = submitted(dir.path());
    let root = dir.path().join("runner");
    let attempts = root.join("attempts");
    let runner =
        wrq_runner::Runner::open(attempts.clone(), wrq_runner::RunnerConfig::default()).unwrap();
    let mut request = RunnerRequest::new("runner-claimed-start", &job.id);
    request.job = Some(job.clone());
    let call = || {
        let (mut client, server) = UnixStream::pair().unwrap();
        writeln!(client, "{}", request.verb).unwrap();
        writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
        crate::runner_service::respond(
            &root,
            &runner,
            &AttemptLocks::default(),
            &RwLock::new(()),
            server,
            ArchiveLimits::default(),
        );
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes).unwrap();
        serde_json::from_slice::<crate::runner_transport::RunnerReply>(&bytes).unwrap()
    };
    let store = runner.retention_store().unwrap();
    assert!(call().not_accepted, "genuinely absent acceptance evidence");
    store.number_start(&job.id).unwrap();
    assert!(store.accepted_start(&job.id).unwrap());
    assert!(!crate::runner_service::recorded_attempt(&attempts, &job.id).unwrap());
    let assert_uncertain = |reply: crate::runner_transport::RunnerReply| {
        assert!(!reply.not_accepted && !reply.safe_to_release);
        assert!(reply.attempt.is_none());
        assert!(reply
            .error
            .unwrap()
            .starts_with("cannot recover the recorded attempt"));
    };
    assert_uncertain(call());
    rusqlite::Connection::open(attempts.join("attempts.sqlite"))
        .unwrap()
        .execute("DROP TABLE accepted_starts", [])
        .unwrap();
    assert_uncertain(call());
}

#[test]
fn claimed_start_record_probe_distinguishes_absence_from_metadata_error() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(!crate::runner_service::recorded_attempt(root.path(), "job").unwrap());
    fs::write(root.path().join("expired.sqlite"), b"corrupt").unwrap();
    let error = crate::runner_service::recorded_attempt(root.path(), "job").unwrap_err();
    assert!(error.to_string().contains("check attempt record"));
}

fn assert_runner_retention_updates(
    runner_root: &std::path::Path,
    call: &impl Fn(&RunnerRequest) -> crate::runner_transport::RunnerReply,
) {
    use wrq_runner::RetentionStore;
    let store = wrq_runner::SqliteAttemptDb::open(&runner_root.join("attempts")).unwrap();
    let mut retain = RunnerRequest::new("runner-retain", "");
    retain.checkpoint_refs = std::collections::BTreeSet::from(["checkpoint-1".into()]);
    retain.live_attempts = std::collections::BTreeSet::from(["live-1".into()]);
    assert!(call(&retain).error.is_none());
    let saved = store.retention_state().unwrap();
    assert_eq!(
        saved.checkpoint_refs.as_ref(),
        Some(&retain.checkpoint_refs)
    );
    assert_eq!(saved.live, retain.live_attempts);

    retain.checkpoint_refs.clear();
    retain.live_attempts.clear();
    retain.retired_attempts = std::collections::BTreeSet::from(["checkpoint-1".into()]);
    assert!(call(&retain).error.is_none());
    let saved = store.retention_state().unwrap();
    assert_eq!(saved.checkpoint_refs, Some(retain.checkpoint_refs));
    assert_eq!(saved.live, retain.live_attempts);
    assert_eq!(saved.retired, retain.retired_attempts);
    assert_eq!(
        saved.accepted.into_keys().collect::<Vec<_>>(),
        ["future-start"]
    );
}
