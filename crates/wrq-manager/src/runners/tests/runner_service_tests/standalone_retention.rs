/// Poll `check` until it answers `Ok`. The ceiling is generous because a loaded host starts a
/// container in tens of seconds; a timeout names what was awaited and what was last seen.
fn wait_for<T>(what: &str, mut check: impl FnMut() -> Result<T, String>) -> T {
    let ceiling = Duration::from_secs(120);
    let begin = Instant::now();
    loop {
        let seen = match check() {
            Ok(value) => return value,
            Err(seen) => seen,
        };
        assert!(
            begin.elapsed() < ceiling,
            "gave up after {}s waiting for {what}; last seen: {seen}",
            ceiling.as_secs()
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
    }
}

#[test]
fn an_empty_attempt_entry_is_read_by_the_maintenance_pass() {
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(root.path().join("attempts"), Default::default()).unwrap();
    let expired = root.path().join("attempts/expired/log-fixture");
    fs::create_dir_all(expired.parent().unwrap()).unwrap();
    fs::write(&expired, b"").unwrap();
    let error = crate::runner_service::retain_archives(root.path(), &runner).unwrap_err();
    assert!(
        error.to_string().contains("EOF while parsing a value"),
        "{error:#}"
    );
}

#[test]
fn docker_runner_retains_outcomes_and_collects_archives_without_a_coordinator() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let coordinator_root = root.join("client");
    fs::create_dir(&coordinator_root).unwrap();
    let runner_root = root.join("runner");
    fs::create_dir(&runner_root).unwrap();
    let (job, archive) = submitted(&coordinator_root);
    let topology = wrq_core::CpuTopology::parse(
        None,
        None,
        &[wrq_core::CpuFacts {
            id: 0,
            core_id: None,
            thread_siblings_list: None,
        }],
    )
    .unwrap();
    let config = wrq_runner::RunnerConfig {
        host: format!("runner-{}", root.file_name().unwrap().to_string_lossy()),
        topology: Some(topology.clone()),
        disk_device: Some("wrq_missing_device_751".into()),
        retention_age: Duration::ZERO,
        archive_retention_age: Duration::ZERO,
        disk_floor: 0,
        ..Default::default()
    };
    // Seed these before maintenance starts: direct writes bypass its archive lock.
    fs::create_dir_all(runner_root.join("attempts")).unwrap();
    crate::runner_service::protect_attempt(&runner_root, "checkpoint-1").unwrap();
    crate::runner_service::protect_attempt(&runner_root, "future-start").unwrap();
    let claim_store = wrq_runner::Runner::open(runner_root.join("attempts"), config.clone())
        .unwrap()
        .image_claims();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread_root = runner_root.clone();
    let task = std::thread::spawn(move || {
        crate::runner_service::serve_inner(
            &thread_root,
            config,
            ArchiveLimits::default(),
            &thread_stop,
            Duration::from_millis(100),
        )
        .unwrap();
    });
    wait_for("the runner socket", || {
        if runner_root.join("runner.sock").exists() {
            Ok(())
        } else {
            Err(format!("no runner.sock in {}", runner_root.display()))
        }
    });
    let call = |request: &RunnerRequest| {
        let mut out = Vec::new();
        crate::proxy(
            &runner_root,
            &request.verb,
            Cursor::new(serde_json::to_vec(request).unwrap()),
            &mut out,
        )
        .unwrap();
        serde_json::from_slice::<crate::runner_transport::RunnerReply>(&out).unwrap()
    };
    let check = RunnerRequest::new("runner-log-check", "log-fixture");
    assert_eq!(
        call(&check).log_state,
        Some(crate::historical_cache::Remote::Missing)
    );
    fs::create_dir_all(runner_root.join("attempts/expired")).unwrap();
    let fixture_path = runner_root.join("attempts/expired/log-fixture");
    let temporary = fixture_path.with_extension("new");
    let mut fixture = crate::pool_service_tests::ended_attempt();
    fixture.id = "log-fixture".into();
    fs::write(&temporary, serde_json::to_vec(&fixture).unwrap()).unwrap();
    fs::rename(&temporary, &fixture_path).unwrap();
    assert_eq!(
        call(&check).log_state,
        Some(crate::historical_cache::Remote::Expired)
    );
    let mut current = RunnerRequest::new("runner-info", "");
    current.version = wrq_core::PROTOCOL_VERSION;
    let reply = call(&current);
    assert_eq!(reply.version, wrq_core::PROTOCOL_VERSION);
    assert!(reply.error.is_none());
    // The reply tells the coordinator how much room the runner's filesystem has.
    assert!(reply.disk.iter().any(|space| space.total_bytes > 0));
    let writes = reply.disk_writes.unwrap();
    assert_eq!(writes.device, "wrq_missing_device_751");
    assert_eq!(writes.written_today_bytes, None);
    assert_eq!(reply.topology, Some(topology));
    let policy = reply.retention_policy.unwrap();
    assert_eq!(policy.retention_age_secs, 0);
    assert_eq!(policy.disk_floor_bytes, 0);
    assert_eq!(
        policy.log_cap_bytes,
        wrq_runner::RunnerConfig::default().log_cap
    );
    // The previous protocol is refused too: it reads a paused outcome as a string.
    let mut legacy = RunnerRequest::new("runner-info", "");
    legacy.version = wrq_core::PROTOCOL_VERSION - 1;
    assert!(call(&legacy)
        .error
        .unwrap()
        .contains("update the coordinator"));
    let mut incompatible = RunnerRequest::new("runner-info", "");
    incompatible.version = wrq_core::PROTOCOL_VERSION + 1;
    assert!(call(&incompatible)
        .error
        .unwrap()
        .contains("update the runner"));
    incompatible.version = wrq_core::PROTOCOL_VERSION - 2;
    assert!(call(&incompatible)
        .error
        .unwrap()
        .contains("update the coordinator"));
    assert_runner_retention_updates(&runner_root, &call);
    let inspected = || {
        Ok(std::collections::BTreeMap::from([(
            "key".into(),
            format!("sha256:{}", "a".repeat(64)),
        )]))
    };
    let first = claim_store.ready("discard", inspected).unwrap();
    let current = claim_store.ready("discard", inspected).unwrap();
    let mut discard = RunnerRequest::new("runner-discard-image-claim", "discard");
    discard.expected_host = call(&RunnerRequest::new("runner-info", "")).host;
    discard.images = Some(wrq_runner::PreparedImages {
        claim: Some(first),
        ..Default::default()
    });
    assert!(call(&discard).error.is_none());
    assert_eq!(
        claim_store.snapshot().unwrap().claims["discard"].token,
        current
    );
    discard.images.as_mut().unwrap().claim = Some(current);
    assert!(call(&discard).error.is_none());
    assert_eq!(
        claim_store.snapshot().unwrap().claims["discard"].phase,
        wrq_runner::ClaimPhase::Released
    );
    claim_store.ready("lost-reply", inspected).unwrap();
    let mut retain = RunnerRequest::new("runner-retain", "");
    retain.claim_coverage = call(&retain).claim_coverage;
    assert!(retain.claim_coverage.is_some());
    let later = claim_store.ready("later", inspected).unwrap();
    assert!(call(&retain).error.is_none());
    let snapshot = claim_store.snapshot().unwrap();
    assert!(!snapshot.claims.contains_key("lost-reply"));
    assert_eq!(snapshot.claims["later"].token, later);
    let mut request = RunnerRequest::new("runner-start", &job.id);
    request.job = Some(job.clone());
    request.archive = Some(archive);
    request.admission = Some(wrq_core::Admission {
        cpu_rounded_from: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
        id: wrq_core::JobId::new(&job.id),
        cpus: vec![0],
        borrowed: vec![],
        memory_mib: 128,
        tests_pool: None,
    });
    request.verb = "runner-claimed-start".into();
    let refused = call(&request);
    assert_eq!(
        serde_json::to_value(&refused).unwrap()["not_accepted"],
        true
    );
    assert!(refused.attempt.is_none());
    assert!(!runner_root.join("attempts").join(&job.id).exists());
    let attempts = runner_root.join("attempts");
    let accepted_path = attempts.join("accepted-attempts.json");
    let accepted = fs::read(&accepted_path).unwrap();
    let number = wrq_runner::highest_number(&attempts).unwrap();
    let key = "a".repeat(64);
    let old = claim_store.ready(&job.id, inspected).unwrap();
    let current = claim_store.ready(&job.id, inspected).unwrap();
    request.images = Some(wrq_runner::PreparedImages {
        project: format!("wrq-{}", job.id),
        keys: [("job".into(), key)].into(),
        claim: Some(old),
        ..Default::default()
    });
    assert!(
        call(&request).not_accepted,
        "superseded token must be refused"
    );
    request.images.as_mut().unwrap().claim = Some(current);
    assert!(
        call(&request).not_accepted,
        "absent scoped image must be refused"
    );
    assert_eq!(fs::read(&accepted_path).unwrap(), accepted);
    assert_eq!(wrq_runner::highest_number(&attempts).unwrap(), number);
    let replacement = wrq_runner::Runner::open(
        root.join("replacement"),
        wrq_runner::RunnerConfig {
            host: discard.expected_host.clone().unwrap(),
            ..Default::default()
        },
    )
    .unwrap();
    request.images.as_mut().unwrap().claim = Some(
        replacement
            .image_claims()
            .ready(&job.id, inspected)
            .unwrap(),
    );
    let foreign = call(&request);
    assert!(!foreign.not_accepted && !foreign.safe_to_release);
    assert_eq!(
        foreign.error.as_deref(),
        Some("claimed start belongs to a different runner instance")
    );
    request.images.as_mut().unwrap().claim = Some(claim_store.ready(&job.id, inspected).unwrap());
    request.job.as_mut().unwrap().tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "test".into(),
    });
    let unsupported = call(&request);
    assert!(unsupported.attempt.is_none());
    assert_eq!(
        unsupported.error.as_deref(),
        Some("claimed starts are for ordinary container jobs")
    );
    assert_eq!(wrq_runner::highest_number(&attempts).unwrap(), number);
    request.job.as_mut().unwrap().tla = None;
    request.images = None;
    request.verb = "runner-start".into();
    let reply = call(&request);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    let attempt = reply.attempt.unwrap();
    crate::pool_service::cache(&coordinator_root, &attempt, false).unwrap();
    let recover = RunnerRequest::new("runner-recover", &job.id);
    let expired = wait_for("the split runner to finish cleanup", || {
        let reply = call(&recover);
        assert!(!reply.expired, "split maintenance must not prune attempts");
        if let Some(attempt) = reply.attempt.as_ref().filter(|attempt| attempt.cleaned) {
            return Ok(attempt.clone());
        }
        Err(format!(
            "error {:?}, phase {:?}, outcome {:?}",
            reply.error,
            reply.attempt.as_ref().map(|attempt| &attempt.phase),
            reply.attempt.as_ref().map(|attempt| &attempt.outcome),
        ))
    });
    assert_eq!(expired.outcome, Some(wrq_runner::Outcome::Failed(23)));
    // Exercise compatibility with an expiration marker left by an older runner.
    let marker = runner_root.join("attempts/expired").join(&job.id);
    let mut facts = serde_json::to_value(&expired).unwrap();
    facts["log"] = serde_json::json!([]);
    let staging = marker.with_extension("new");
    fs::write(&staging, serde_json::to_vec(&facts).unwrap()).unwrap();
    fs::rename(&staging, &marker).unwrap();
    crate::pool_service::cache(&coordinator_root, &expired, true).unwrap();
    assert!(
        wrq_runner::attempt_version_readonly(&coordinator_root.join("attempts"), &job.id).is_none()
    );
    assert!(crate::http_logs::open(&coordinator_root, &job.id)
        .unwrap_err()
        .is::<crate::http_logs::Expired>());
    let page = call(&RunnerRequest::new("runner-logs", &job.id));
    assert!(page
        .logs
        .iter()
        .any(|line| line.text.contains("logs expired")));
    assert_eq!(
        call(&request).attempt.unwrap().started_ms,
        expired.started_ms
    );
    request.verb = "runner-claimed-start".into();
    let replay = call(&request);
    assert!(!replay.not_accepted);
    assert_eq!(replay.attempt.unwrap().started_ms, expired.started_ms);
    let retained = runner_root.join("attempts/expired").join(&job.id);
    let facts = fs::read(&retained).unwrap();
    fs::write(&retained, b"not valid JSON").unwrap();
    let uncertain = call(&request);
    fs::write(&retained, facts).unwrap();
    assert!(!uncertain.not_accepted && !uncertain.safe_to_release);
    assert!(uncertain.attempt.is_none() && uncertain.error.is_some());
    assert!(uncertain
        .error
        .as_deref()
        .unwrap()
        .starts_with("cannot recover the recorded attempt:"));
    wait_for("unreferenced inputs to expire", || {
        let count = fs::read_dir(runner_root.join("archives")).unwrap().count();
        if count == 0 {
            Ok(())
        } else {
            Err(format!("{count} archive entries left"))
        }
    });
    let missing = call(&RunnerRequest::new("runner-recover", "absent"));
    assert!(missing.error.is_some() && missing.safe_to_release);
    let invalid = call(&RunnerRequest::new("runner-recover", "../outside"));
    assert!(invalid.error.unwrap().contains("invalid job id"));
    stop.store(true, Ordering::Relaxed);
    task.join().unwrap();
    fs::remove_file(fixture_path).unwrap();
}
