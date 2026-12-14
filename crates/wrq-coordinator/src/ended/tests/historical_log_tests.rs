use crate::{
    historical_log::{classify, HistoricalLog},
    Store,
};

#[test]
fn historical_log_states_survive_restart_and_preserve_omission() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::coordinator_tests::submission());
    coordinator.handle(&request, 0).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("0".into());
    job.attempt_number = 1;
    coordinator.store.save(&coordinator.state).unwrap();
    let job = coordinator.state.jobs["job-1"].clone();
    drop(coordinator);
    assert_eq!(
        classify(root.path(), &job, 0, false).unwrap(),
        HistoricalLog::Unreachable
    );
    assert_eq!(
        classify(root.path(), &job, 0, true).unwrap(),
        HistoricalLog::Missing
    );
    let attempt = crate::pool_service_tests::ended_attempt();
    crate::pool_service::cache(root.path(), &attempt, false).unwrap();
    assert_eq!(
        classify(root.path(), &job, 0, true).unwrap(),
        HistoricalLog::Kept { omitted: false }
    );
    assert_eq!(
        classify(root.path(), &job, 0, false).unwrap(),
        HistoricalLog::Unreachable
    );
    let mut value = serde_json::to_value(&attempt).unwrap();
    value["next_log_sequence"] = 3.into();
    let truncated: wrq_runner::Attempt = serde_json::from_value(value).unwrap();
    crate::pool_service::cache(root.path(), &truncated, false).unwrap();
    assert_eq!(
        classify(root.path(), &job, 0, true).unwrap(),
        HistoricalLog::Kept { omitted: true }
    );
    crate::pool_service::cache(root.path(), &attempt, true).unwrap();
    let reopened = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    assert_eq!(
        classify(root.path(), &reopened.state.jobs["job-1"], 0, true).unwrap(),
        HistoricalLog::Expired
    );
    classify(root.path(), &job, 2, true).unwrap_err();
}

#[test]
fn pool_policy_is_unknown_after_unreachable_or_legacy_reply() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let policy = crate::historical_log::RetentionPolicy::from(&wrq_runner::RunnerConfig::default());
    let reply = crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        retention_policy: Some(policy.clone()),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), 1).unwrap();
    assert_eq!(coordinator.retention_policy("0"), Some(&policy));
    crate::pool_service::settle_task(
        &mut coordinator,
        "@0",
        Err(anyhow::anyhow!("unreachable")),
        2,
    )
    .unwrap();
    assert_eq!(coordinator.retention_policy("0"), None);
    let reply = crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), 3).unwrap();
    assert_eq!(coordinator.retention_policy("0"), None);
}

#[test]
fn non_info_failure_and_silence_forget_the_policy() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    coordinator.start_contact_clocks(1);
    let policy = crate::historical_log::RetentionPolicy::from(&wrq_runner::RunnerConfig::default());
    let info = || crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        retention_policy: Some(policy.clone()),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(info()), 2).unwrap();
    crate::pool_service::settle_task(&mut coordinator, "$0", Err(anyhow::anyhow!("offline")), 3)
        .unwrap();
    assert_eq!(coordinator.retention_policy("0"), None);
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(info()), 4).unwrap();
    let silent_ms = coordinator.state.pool.as_ref().unwrap().hosts["0"]
        .ledger
        .config()
        .contact
        .silent_after_secs
        * 1000;
    coordinator.contact_tick(4 + silent_ms).unwrap();
    assert_eq!(coordinator.retention_policy("0"), None);
    coordinator.host_answered("0", 5 + silent_ms);
    assert_eq!(coordinator.retention_policy("0"), None);
}

#[test]
fn retention_policy_uses_runner_config_and_legacy_policy_is_unknown() {
    let config = wrq_runner::RunnerConfig {
        retention_age: std::time::Duration::from_secs(123),
        disk_floor: 456,
        log_cap: 789,
        ..Default::default()
    };
    let policy = crate::historical_log::RetentionPolicy::from(&config);
    assert_eq!(policy.retention_age_secs, 123);
    assert_eq!(policy.disk_floor_bytes, 456);
    assert_eq!(policy.log_cap_bytes, 789);
    let mut wire = serde_json::to_value(crate::runner_transport::RunnerReply::default()).unwrap();
    wire.as_object_mut().unwrap().remove("retention_policy");
    let legacy: crate::runner_transport::RunnerReply = serde_json::from_value(wire).unwrap();
    assert_eq!(legacy.retention_policy, None);
}
