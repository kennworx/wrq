fn queue_hold(reason: Option<&str>) -> Request {
    let mut request = Request::new("queue-hold");
    request.reason = reason.map(str::to_owned);
    request
}

// r[verify jobs.queue-hold]
#[test]
fn a_held_queue_admits_nothing_accepts_jobs_and_survives_a_restart() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let reply = coordinator
        .handle(&queue_hold(Some("deploying 3f2a9c1")), 1_000)
        .unwrap();
    let hold = wrq_core::QueueHold {
        since: wrq_core::UnixMillis::from_millis(1_000),
        reason: "deploying 3f2a9c1".into(),
    };
    assert_eq!(reply.queue_hold, Some(hold.clone()));
    // A job submitted during the hold is accepted and waits.
    let id = queued(&mut coordinator);
    assert!(coordinator.state.ledger.admit_all().is_empty());
    assert_eq!(coordinator.state.jobs[&id].phase, Phase::Queued);
    // Holding again changes nothing: the first hold's time and reason stay.
    let again = coordinator
        .handle(&queue_hold(Some("another")), 2_000)
        .unwrap();
    assert_eq!(again.queue_hold, Some(hold.clone()));

    drop(coordinator);
    let mut restarted = open(dir.path());
    let status = restarted.handle(&Request::new("status"), 3_000).unwrap();
    assert_eq!(status.queue_hold, Some(hold));
    assert!(restarted.state.ledger.admit_all().is_empty());

    let released = restarted
        .handle(&Request::new("queue-release"), 4_000)
        .unwrap();
    assert_eq!(released.queue_hold, None);
    assert_eq!(restarted.state.ledger.admit_all().len(), 1);
    let twice = restarted
        .handle(&Request::new("queue-release"), 5_000)
        .unwrap();
    assert_eq!(twice.queue_hold, None, "releasing a free queue is harmless");
}

#[test]
fn deploy_hold_expires_without_ending_a_running_job() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    assert_eq!(coordinator.state.ledger.admit_all().len(), 1);
    coordinator.state.jobs.get_mut(&id).unwrap().phase = Phase::Running;
    let mut hold = Request::new("deploy-hold");
    assert!(coordinator.handle(&hold, 1_000).is_err());
    hold.hold_limit_minutes = Some(1);
    assert!(coordinator.handle(&hold, 1_000).is_err());
    hold.reason = Some("deploying test".into());
    coordinator.handle(&hold, 1_000).unwrap();
    assert!(coordinator.handle(&hold, 1_001).is_err());

    let mut reload = Request::new("deploy-reload");
    reload.reason.clone_from(&hold.reason);
    assert_eq!(
        coordinator.handle(&reload, 2_000).unwrap().progress,
        "waiting"
    );
    reload.id = Some("candidate".into());
    assert_eq!(
        coordinator.handle(&reload, 2_000).unwrap_err().to_string(),
        "deploy queue is not drained"
    );
    reload.id = None;
    let status = Request::new("queue-status");
    assert_eq!(
        coordinator.handle(&status, 2_000).unwrap().progress,
        "deploy hold limit: 1m; 59s left"
    );
    coordinator.expire_deploy_hold(60_999).unwrap();
    assert!(coordinator.state.queue_hold().is_some());
    assert!(coordinator
        .handle(&reload, 61_000)
        .unwrap_err()
        .to_string()
        .contains("expired"));
    coordinator.expire_deploy_hold(61_000).unwrap();
    assert_eq!(coordinator.state.jobs[&id].phase, Phase::Running);
    assert!(coordinator
        .handle(&reload, 61_001)
        .unwrap_err()
        .to_string()
        .contains("expired"));
    drop(coordinator);

    let mut coordinator = open(dir.path());
    let reply = coordinator.handle(&status, 62_000).unwrap();
    assert!(reply.queue_hold.is_none());
    assert_eq!(
        reply.progress,
        "queue hold expired after 1m; queue released"
    );
}

#[test]
fn unlimited_deploy_hold_waits_until_its_owner_releases_it() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let mut hold = Request::new("deploy-hold");
    hold.hold_limit_minutes = Some(0);
    hold.reason = Some("deploying test".into());
    coordinator.handle(&hold, 1_000).unwrap();
    coordinator.expire_deploy_hold(1_000_000).unwrap();
    let status = Request::new("queue-status");
    assert_eq!(
        coordinator.handle(&status, 1_000_000).unwrap().progress,
        "deploy hold limit: unlimited"
    );
    let mut request = Request::new("deploy-reload");
    request.reason.clone_from(&hold.reason);
    assert!(coordinator
        .handle(&request, 1_000_000)
        .unwrap()
        .progress
        .is_empty());
    let mut release = Request::new("deploy-release");
    coordinator.handle(&release, 1_000_000).unwrap();
    assert!(coordinator.state.queue_hold().is_some());
    release.reason.clone_from(&hold.reason);
    coordinator.handle(&release, 1_000_001).unwrap();
    assert!(coordinator.state.queue_hold().is_none());
    coordinator.handle(&queue_hold(None), 1_000_002).unwrap();
    coordinator.handle(&release, 1_000_003).unwrap();
    assert!(
        coordinator.state.queue_hold().is_some(),
        "cleanup never releases a manual hold"
    );
}

#[test]
fn legacy_reader_never_inherits_the_deploy_hold() {
    use crate::Store;

    #[derive(serde::Deserialize)]
    struct StoredHold {
        since_ms: u64,
        reason: String,
    }

    #[derive(serde::Deserialize)]
    struct LegacyLedger {
        queue_hold: Option<StoredHold>,
    }
    for pooled in [false, true] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = open(dir.path());
        if pooled {
            coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
        }
        let read = |coordinator: &crate::Manager<SqliteStore>| {
            let state = coordinator.store.load().unwrap().unwrap();
            let value = state
                .pool
                .as_ref()
                .map_or_else(|| serde_json::to_value(&state.ledger), serde_json::to_value);
            serde_json::from_value::<LegacyLedger>(value.unwrap())
                .unwrap()
                .queue_hold
        };
        coordinator.handle(&queue_hold(Some("manual")), 1).unwrap();
        let stored = read(&coordinator).unwrap();
        assert_eq!((stored.since_ms, stored.reason.as_str()), (1, "manual"));
        coordinator
            .handle(&Request::new("queue-release"), 2)
            .unwrap();
        let mut hold = Request::new("deploy-hold");
        hold.reason = Some("deploying test".into());
        hold.hold_limit_minutes = Some(1);
        coordinator.handle(&hold, 3).unwrap();
        assert!(
            read(&coordinator).is_none(),
            "an older reader must see an open queue"
        );
        assert!(coordinator
            .store
            .load()
            .unwrap()
            .unwrap()
            .queue_hold()
            .is_some());
        coordinator
            .handle(&Request::new("queue-release"), 4)
            .unwrap();
        assert!(coordinator.state.queue_hold().is_none());
    }
}

#[test]
fn deploy_dispatch_refuses_unknown_verbs_and_release_during_image_cleanup() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let error = coordinator
        .handle(&Request::new("deploy-unknown"), 1)
        .unwrap_err();
    assert_eq!(error.to_string(), "unknown vm verb deploy-unknown");
    let operation = std::sync::Arc::new(());
    coordinator.job_image_apply = std::sync::Arc::downgrade(&operation);
    let error = coordinator
        .handle(&Request::new("deploy-release"), 1)
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "cannot release the queue during job image cleanup"
    );
}
