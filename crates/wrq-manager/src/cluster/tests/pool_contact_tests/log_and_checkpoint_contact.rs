#[test]
fn a_log_page_counts_as_contact_only_from_the_jobs_own_runner() {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("job-1"));
    rig.step(0);
    let job = rig.job("job-1").clone();
    let fetch = |client: Scripted| {
        let remotes = Runners::from([("0".into(), Arc::new(client) as Arc<dyn RunnerClient>)]);
        let replied = std::cell::RefCell::new(Vec::new());
        let page = crate::pool_service::fetch_logs(&remotes, &job, 0, &replied);
        (page.is_ok(), replied.take())
    };
    assert_eq!(
        fetch(Scripted(Box::new(|_| reply_of("0")))),
        (true, vec!["0".to_owned()])
    );
    assert_eq!(
        fetch(Scripted(Box::new(|_| reply_of("1")))),
        (false, vec![])
    );
    assert_eq!(
        fetch(Scripted(Box::new(|_| Err(fault_of(Some("0")))))),
        (false, vec!["0".to_owned()])
    );
    assert_eq!(
        fetch(Scripted(Box::new(|_| Err(fault_of(Some("1")))))),
        (false, vec![])
    );
    assert_eq!(
        fetch(Scripted(Box::new(|_| bail!("runner transport: timed out")))),
        (false, vec![])
    );
}

/// A paused TLA run with a kept checkpoint on host 0, whose runner then goes silent.
fn paused_run_on_a_silent_host() -> (Rig, String, crate::Request) {
    let mut rig = Rig::new(&["linux/amd64"]);
    let mut tla = crate::manager_tests::tla_submission();
    tla.source.project = "model-project".into();
    tla.source.branch = Some("model-branch".into());
    tla.source.repository = Some("git.example/model/repo".into());
    let id = tla.id.clone();
    rig.submit(tla);
    rig.step(0);
    rig.coordinator.state.finish(&JobId::new(&id));
    let job = rig.coordinator.state.jobs.get_mut(&id).unwrap();
    job.phase = Phase::Paused;
    job.outcome = Some(Outcome::Paused("at cap".into()));
    job.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: id.clone(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    rig.coordinator.runners = rig.remotes.clone();
    rig.silence("0");
    rig.step(31_000);
    assert_eq!(
        rig.pool().host_state("0").map(HostState::name),
        Some("silent")
    );
    let mut resume = crate::Request::new("resume");
    resume.id = Some(id.clone());
    (rig, id, resume)
}

#[test]
fn pool_job_source_is_retained_on_submit_and_resume() {
    let mut rig = Rig::new(&["linux/amd64"]);
    let mut tla = crate::manager_tests::tla_submission();
    tla.source.project = "model-project".into();
    tla.source.branch = Some("model-branch".into());
    tla.source.repository = Some("git.example/model/repo".into());
    rig.submit(tla);
    let queued = serde_json::to_value(rig.pool()).unwrap();
    let source = &queued["waiting"][0]["source"];
    assert_eq!(source["project"], "model-project");
    assert_eq!(source["branch"], "model-branch");
    assert_eq!(source["repository"], "git.example/model/repo");
    assert!(source["forge"].is_null());

    let (mut rig, id, resume) = paused_run_on_a_silent_host();
    rig.answer("0");
    rig.coordinator.handle(&resume, 33_000).unwrap();
    let saved = serde_json::to_value(rig.pool()).unwrap();
    assert_eq!(saved["waiting"][0]["request"]["id"], id);
    assert_eq!(&saved["waiting"][0]["source"], source);
}

#[test]
fn a_checkpoint_check_counts_as_contact_when_the_hosts_runner_replies() {
    let (mut rig, id, resume) = paused_run_on_a_silent_host();
    // A dead transport is a miss and the resume is refused.
    rig.coordinator.handle(&resume, 32_000).unwrap_err();
    assert_eq!(
        rig.pool().host_state("0").map(HostState::name),
        Some("silent")
    );
    // Another runner's reply is no contact either.
    let wrong = Scripted(Box::new(|_| reply_of("1")));
    rig.coordinator
        .runners
        .insert("0".into(), Arc::new(wrong) as Arc<dyn RunnerClient>);
    rig.coordinator.handle(&resume, 32_000).unwrap_err();
    assert_eq!(
        rig.pool().host_state("0").map(HostState::name),
        Some("silent")
    );
    // The host's own reply is contact, and the resume is queued.
    rig.coordinator.runners = rig.remotes.clone();
    rig.answer("0");
    rig.coordinator.handle(&resume, 33_000).unwrap();
    assert_eq!(rig.pool().host_state("0").map(HostState::name), Some("up"));
    assert_eq!(rig.job(&id).phase, Phase::Queued);
}

#[test]
fn a_refused_resume_still_counts_the_hosts_own_error_reply_as_contact() {
    let (mut rig, id, resume) = paused_run_on_a_silent_host();
    let missing = Scripted(Box::new(|_| Err(fault_of(Some("0")))));
    rig.coordinator
        .runners
        .insert("0".into(), Arc::new(missing) as Arc<dyn RunnerClient>);
    rig.coordinator.handle(&resume, 32_000).unwrap_err();
    // The refusal gave the queue back, but the host did answer.
    assert_eq!(rig.pool().host_state("0").map(HostState::name), Some("up"));
    assert_eq!(rig.job(&id).phase, Phase::Paused);
    assert!(rig.pool().hosts["0"].available);
}

#[test]
fn a_single_host_coordinator_and_a_job_on_an_unknown_host_ignore_contact() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = crate::store_tests::state().ledger.config().clone();
    let mut single = Manager::open(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        config,
        120_000,
    )
    .unwrap();
    single.start_contact_clocks(0);
    single.host_answered("0", 1);
    single.contact_tick(2).unwrap();
    assert!(single.state.pool.is_none());

    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("job-1"));
    rig.step(0);
    let job = rig.coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("ghost".into());
    rig.coordinator.contact_tick(1_000_000).unwrap();
    assert_eq!(rig.job("job-1").phase, Phase::Running);
    assert_eq!(rig.job("job-1").contact, JobContact::Running);
    rig.coordinator.state.jobs.get_mut("job-1").unwrap().host = None;
    rig.coordinator.contact_tick(1_000_001).unwrap();
    assert_eq!(rig.job("job-1").phase, Phase::Running);
}
