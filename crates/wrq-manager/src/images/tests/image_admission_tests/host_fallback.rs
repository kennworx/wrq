#[test]
fn unpinned_image_checks_fallback_across_hosts_and_release_per_host() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.to_path_buf(),
        pool,
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    let mut submission = crate::manager_tests::submission();
    submission.lease = None;
    submission.archive =
        crate::archive_tests::archive_files(&[("compose.yml", "services: {job: {build: .}}")]);
    let id = submission.id.clone();
    let job_id = wrq_core::JobId::new(&id);
    request.submission = Some(submission);
    assert!(coordinator.handle(&request, 0).unwrap().error.is_none());

    // Job becomes ready on host "1" with a distinct prepared image tag, without pinning.
    let mut ready_1 = wrq_runner::PreparedImages::default();
    ready_1.keys.insert("job".into(), "key-on-1".into());
    coordinator
        .image_checks
        .ready
        .insert((id.clone(), Some("1".into())), ready_1);
    assert!(coordinator.image_checks.has_prepared_images_on(&id, "1"));
    assert!(!coordinator.image_checks.has_prepared_images_on(&id, "0"));
    assert_eq!(
        coordinator
            .state
            .pool
            .as_ref()
            .unwrap()
            .pinned_host(&job_id),
        None
    );

    // Host "0" sees admission_on == None (needs probe on "0"), while host "1" sees Some(true).
    let job = coordinator.state.jobs.get(&id).unwrap().clone();
    assert_eq!(
        coordinator.image_checks.admission_on(&job, Some("1")),
        Some(true)
    );
    assert_eq!(coordinator.image_checks.admission_on(&job, Some("0")), None);

    // Releasing an active probe on host "0" preserves ready images on healthy host "1".
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    coordinator.image_checks.track_on(&job, Some("0"), move || {
        std::thread::spawn(move || {
            let _ = rx.recv();
            Ok((Check::Absent, Vec::new(), None))
        })
    });
    assert_eq!(
        coordinator.image_checks.admission_on(&job, Some("0")),
        Some(false)
    );
    assert_eq!(coordinator.image_checks.release_host("0"), vec![id.clone()]);
    assert!(coordinator.image_checks.has_prepared_images_on(&id, "1"));
    let _ = tx.send(());

    // Active probe on host "0" is released when host "0"'s accept policy excludes the job.
    let (tx2, rx2) = std::sync::mpsc::channel::<()>();
    coordinator.image_checks.track_on(&job, Some("0"), move || {
        std::thread::spawn(move || {
            let _ = rx2.recv();
            Ok((Check::Absent, Vec::new(), None))
        })
    });
    coordinator.state.jobs.get_mut(&id).unwrap().progress = Some(crate::Progress {
        waiting_for: Some("building image (1 s)".into()),
        ..Default::default()
    });
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .accept = Some(wrq_core::PoolAccept {
        kinds: Some(vec![]),
        ..Default::default()
    });
    let pool = coordinator.state.pool.as_ref().unwrap();
    let ineligible = coordinator
        .image_checks
        .release_ineligible_probes(|jid, host| {
            pool.host_accepts_waiting(host, &wrq_core::JobId::new(jid))
        });
    assert_eq!(ineligible, vec![id.clone()]);
    let _ = tx2.send(());

    // drain_host clears job.progress for jobs actively probing on the drained host.
    let (tx3, rx3) = std::sync::mpsc::channel::<()>();
    coordinator.image_checks.track_on(&job, Some("1"), move || {
        std::thread::spawn(move || {
            let _ = rx3.recv();
            Ok((Check::Absent, Vec::new(), None))
        })
    });
    coordinator.state.jobs.get_mut(&id).unwrap().progress = Some(crate::Progress {
        waiting_for: Some("building image (2 s)".into()),
        ..Default::default()
    });
    coordinator.start_drain_host(None, "1").unwrap();
    assert!(coordinator.state.jobs[&id].progress.is_none());
    let _ = tx3.send(());

    // Admitting on host "0" takes host "0"'s PreparedImages and cleans up host "1"'s entry.
    let mut ready_0 = wrq_runner::PreparedImages::default();
    ready_0.keys.insert("job".into(), "key-on-0".into());
    coordinator
        .image_checks
        .ready
        .insert((id.clone(), Some("0".into())), ready_0);
    let mut ready_1_again = wrq_runner::PreparedImages::default();
    ready_1_again.keys.insert("job".into(), "key-on-1".into());
    coordinator
        .image_checks
        .ready
        .insert((id.clone(), Some("1".into())), ready_1_again);
    let taken = coordinator
        .image_checks
        .take_on(&id, Some("0"))
        .expect("prepared images for host 0");
    assert_eq!(taken.keys.get("job").map(String::as_str), Some("key-on-0"));
    assert!(!coordinator.image_checks.has_prepared_images_on(&id, "0"));
    assert!(!coordinator.image_checks.has_prepared_images_on(&id, "1"));
}

#[test]
fn refresh_images_clears_legacy_direct_container_pins_and_progress() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.to_path_buf(),
        pool,
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    let mut submission = crate::manager_tests::submission();
    submission.lease = None;
    let id = submission.id.clone();
    let job_id = wrq_core::JobId::new(&id);
    request.submission = Some(submission);
    assert!(coordinator.handle(&request, 0).unwrap().error.is_none());

    // Replace the pool queue entry with a legacy direct-container pin and stale build progress.
    let pool = coordinator.state.pool.as_mut().unwrap();
    assert!(pool.withdraw(&job_id));
    pool.submit(wrq_core::PoolJob {
        request: wrq_core::JobRequest {
            id: job_id.clone(),
            kind: wrq_core::JobKind::Container,
            size: None,
            cpus: Some(1),
            memory_mib: Some(512),
            priority: None,
        },
        name: Some("test".into()),
        source: None,
        platforms: Some(vec!["linux/amd64".into()]),
        volumes: std::collections::BTreeSet::new(),
        pinned: Some("0".into()),
        requires_privileged: false,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        ci: false,
    })
    .unwrap();
    assert_eq!(pool.pinned_host(&job_id), Some("0"));
    // Hold the queue so tick runs refresh_images without needing a remote runner to start the job.
    pool.hold_queue(wrq_core::QueueHold {
        reason: "test".into(),
        since: wrq_core::UnixMillis::from_millis(0),
    });
    coordinator.state.jobs.get_mut(&id).unwrap().progress = Some(crate::Progress {
        waiting_for: Some("building image (1 s)".into()),
        ..Default::default()
    });
    let remotes = std::collections::BTreeMap::new();
    let mut tasks = std::collections::BTreeMap::new();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 1).unwrap();
    assert_eq!(
        coordinator
            .state
            .pool
            .as_ref()
            .unwrap()
            .pinned_host(&job_id),
        None
    );
    assert!(coordinator.state.jobs[&id].progress.is_none());
}
