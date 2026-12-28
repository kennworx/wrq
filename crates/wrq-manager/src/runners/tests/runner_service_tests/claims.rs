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
    let accepted = attempts.join("accepted-attempts.json");
    assert!(call().not_accepted, "genuinely absent acceptance evidence");
    crate::runner_service::protect_attempt(&root, &job.id).unwrap();
    let ids: std::collections::BTreeSet<String> =
        serde_json::from_slice(&fs::read(&accepted).unwrap()).unwrap();
    assert!(ids.contains(&job.id));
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
    fs::remove_file(&accepted).unwrap();
    std::os::unix::fs::symlink("missing", &accepted).unwrap();
    assert_uncertain(call());
}

#[test]
fn claimed_start_record_probe_distinguishes_absence_from_metadata_error() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(!crate::runner_service::recorded_attempt(root.path(), "job").unwrap());
    fs::write(root.path().join("expired"), b"not a directory").unwrap();
    let error = crate::runner_service::recorded_attempt(root.path(), "job").unwrap_err();
    assert!(error.to_string().contains("check attempt record"));
}

fn assert_runner_retention_updates(
    runner_root: &std::path::Path,
    call: &impl Fn(&RunnerRequest) -> crate::runner_transport::RunnerReply,
) {
    let mut retain = RunnerRequest::new("runner-retain", "");
    retain.checkpoint_refs = std::collections::BTreeSet::from(["checkpoint-1".into()]);
    retain.live_attempts = std::collections::BTreeSet::from(["live-1".into()]);
    assert!(call(&retain).error.is_none());
    assert_eq!(
        serde_json::from_slice::<std::collections::BTreeSet<String>>(
            &fs::read(runner_root.join("attempts/checkpoint-references.json")).unwrap()
        )
        .unwrap(),
        retain.checkpoint_refs
    );
    assert_eq!(
        serde_json::from_slice::<std::collections::BTreeSet<String>>(
            &fs::read(runner_root.join("attempts/live-attempts.json")).unwrap()
        )
        .unwrap(),
        retain.live_attempts
    );
    retain.checkpoint_refs.clear();
    retain.live_attempts.clear();
    retain.retired_attempts = std::collections::BTreeSet::from(["checkpoint-1".into()]);
    assert!(call(&retain).error.is_none());
    for (name, expected) in [
        ("live-attempts", &retain.live_attempts),
        ("retired-attempts", &retain.retired_attempts),
    ] {
        assert_eq!(
            &serde_json::from_slice::<std::collections::BTreeSet<String>>(
                &fs::read(runner_root.join(format!("attempts/{name}.json"))).unwrap()
            )
            .unwrap(),
            expected
        );
    }
    assert_eq!(
        serde_json::from_slice::<std::collections::BTreeSet<String>>(
            &fs::read(runner_root.join("attempts/checkpoint-references.json")).unwrap()
        )
        .unwrap(),
        retain.checkpoint_refs
    );
    assert_eq!(
        serde_json::from_slice::<std::collections::BTreeSet<String>>(
            &fs::read(runner_root.join("attempts/accepted-attempts.json")).unwrap()
        )
        .unwrap(),
        std::collections::BTreeSet::from(["future-start".into()])
    );
}
