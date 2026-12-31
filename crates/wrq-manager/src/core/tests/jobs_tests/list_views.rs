#[test]
fn dynamic_list_values_match_old_order_and_attempt_times() {
    use wrq_core::{JobId, JobKind, JobRequest};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    assert_eq!(coordinator.state.ledger.admit_all().len(), 1);
    let mut running = coordinator.state.jobs["job-1"].clone();
    running.phase = wrq_runner::Phase::Running;
    let mut attempt =
        crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after("job-1", 0, &[]));
    let now = crate::service::now();
    attempt.started_ms = now - 5000;
    attempt.ended_ms = None;
    running.attempt = Some(attempt.clone());
    coordinator.state.jobs.insert(running.id.clone(), running);
    let mut frozen = coordinator.state.jobs["job-1"].clone();
    frozen.id = "frozen".into();
    frozen.frozen = true;
    coordinator.state.jobs.insert(frozen.id.clone(), frozen);
    for (id, priority, held) in [
        ("low", 1, false),
        ("high", 99, false),
        ("same", 99, false),
        ("held", 50, true),
    ] {
        let mut job = coordinator.state.jobs["job-1"].clone();
        job.id = id.into();
        job.phase = wrq_runner::Phase::Queued;
        job.attempt = None;
        coordinator.state.jobs.insert(id.into(), job);
        coordinator
            .state
            .ledger
            .submit(JobRequest {
                id: JobId::new(id),
                kind: JobKind::Container,
                priority: Some(priority),
                cpus: Some(1),
                memory_mib: Some(64),
                size: None,
            })
            .unwrap();
        if held {
            assert!(coordinator.state.ledger.hold(&JobId::new(id)));
        }
    }
    let mut ended = coordinator.state.jobs["job-1"].clone();
    ended.id = "ended".into();
    ended.phase = wrq_runner::Phase::Ended;
    attempt.ended_ms = Some(now - 1000);
    ended.attempt = Some(attempt);
    let mut paused = ended.clone();
    paused.id = "paused".into();
    paused.phase = wrq_runner::Phase::Paused;
    coordinator.state.jobs.insert(paused.id.clone(), paused);
    coordinator.state.jobs.insert(ended.id.clone(), ended);
    coordinator.state.ledger.hold_queue(wrq_core::QueueHold {
        since: wrq_core::UnixMillis::from_millis(now),
        reason: "test".into(),
    });
    let mut cache = crate::jobs::ListViewCache::default();
    let snapshot = cache.publish(&mut coordinator.state, "fixture");
    for (id, position) in [
        ("job-1", None),
        ("frozen", None),
        ("high", Some(1)),
        ("same", Some(2)),
        ("held", Some(3)),
        ("low", Some(4)),
        ("ended", None),
        ("paused", None),
    ] {
        let compact = snapshot.jobs[id].as_ref().as_ref().unwrap();
        let old = crate::http_views::job(
            &coordinator.state,
            &coordinator.state.jobs[id],
            "fixture",
            false,
        )
        .unwrap();
        let (elapsed, actual_position, _) =
            crate::jobs::list_dynamic(&snapshot, compact, wrq_core::UnixMillis::from_millis(now));
        assert_eq!(actual_position, position, "{id}");
        assert_eq!(serde_json::json!(actual_position), old["position"], "{id}");
        let old_elapsed = old["elapsed_s"].as_u64().unwrap();
        assert!(old_elapsed >= elapsed && old_elapsed <= elapsed + 1, "{id}");
        let (later, later_position, _) = crate::jobs::list_dynamic(
            &snapshot,
            compact,
            wrq_core::UnixMillis::from_millis(now + 10_000),
        );
        assert_eq!(later_position, position);
        assert_eq!(
            later,
            elapsed
                + if id == "job-1" || id == "frozen" {
                    10
                } else {
                    0
                },
            "{id}"
        );
    }
    let compact = snapshot.jobs["job-1"].as_ref().as_ref().unwrap();
    assert_eq!(
        crate::jobs::list_dynamic(
            &snapshot,
            compact,
            wrq_core::UnixMillis::from_millis(now - 10_000)
        )
        .0,
        0
    );
}

#[test]
fn dynamic_list_positions_follow_pool_order() {
    use wrq_core::{JobId, JobKind, JobRequest};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut high = coordinator.state.jobs["job-1"].clone();
    high.id = "high".into();
    coordinator.state.jobs.insert(high.id.clone(), high);
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    pool.submit(wrq_core::PoolJob {
        source: None,
        name: None,
        request: JobRequest {
            id: JobId::new("low"),
            kind: JobKind::Container,
            priority: Some(1),
            cpus: Some(1),
            memory_mib: Some(64),
            size: None,
        },
        platforms: None,
        volumes: std::collections::BTreeSet::new(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    })
    .unwrap();
    pool.submit(wrq_core::PoolJob {
        source: None,
        name: None,
        request: JobRequest {
            id: JobId::new("high"),
            kind: JobKind::Container,
            priority: Some(99),
            cpus: Some(1),
            memory_mib: Some(64),
            size: None,
        },
        platforms: None,
        volumes: std::collections::BTreeSet::new(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    })
    .unwrap();
    coordinator.state.pool = Some(pool);
    let mut cache = crate::jobs::ListViewCache::default();
    let pool_snapshot = cache.publish(&mut coordinator.state, "fixture");
    let compact = pool_snapshot.jobs["high"].as_ref().as_ref().unwrap();
    assert_eq!(
        crate::jobs::list_dynamic(&pool_snapshot, compact, wrq_core::UnixMillis::default()).1,
        Some(1)
    );
}

#[test]
fn compact_views_preserve_model_specific_fields() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut model = coordinator.state.jobs["job-1"].clone();
    model.id = "model-1".into();
    model.name = "model".into();
    model.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
    model.tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "test".into(),
    });
    coordinator.state.jobs.insert(model.id.clone(), model);
    let mut cache = crate::jobs::ListViewCache::default();
    let snapshot = cache.publish(&mut coordinator.state, "fixture");
    let mut actual =
        serde_json::to_value(snapshot.jobs["model-1"].as_ref().as_ref().unwrap()).unwrap();
    let mut expected = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs["model-1"],
        "fixture",
        false,
    )
    .unwrap();
    actual.as_object_mut().unwrap().remove("queued_s_ago");
    expected.as_object_mut().unwrap().remove("queued_s_ago");
    expected.as_object_mut().unwrap().remove("elapsed_s");
    expected.as_object_mut().unwrap().remove("position");
    assert_eq!(actual, expected);
}

#[test]
fn compact_views_refresh_only_changed_jobs() {
    use std::sync::Arc;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut second = coordinator.state.jobs["job-1"].clone();
    second.id = "job-2".into();
    coordinator.state.jobs.insert(second.id.clone(), second);
    let mut cache = crate::jobs::ListViewCache::default();
    let snapshot = cache.publish(&mut coordinator.state, "fixture");
    assert!(snapshot.pool.is_none());
    assert_eq!(
        snapshot.ledger.config().allow_privileged,
        coordinator.state.ledger.config().allow_privileged
    );
    let first = snapshot.jobs;
    let before = Arc::clone(&first["job-1"]);
    let other = Arc::clone(&first["job-2"]);
    let unchanged = cache.publish(&mut coordinator.state, "fixture").jobs;
    assert!(Arc::ptr_eq(&before, &unchanged["job-1"]));
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Ended;
    let changed = cache.publish(&mut coordinator.state, "fixture").jobs;
    assert!(!Arc::ptr_eq(&before, &changed["job-1"]));
    assert!(Arc::ptr_eq(&other, &changed["job-2"]));
    assert_ne!(
        serde_json::to_value(before.as_ref().as_ref().unwrap()).unwrap()["state"],
        serde_json::to_value(changed["job-1"].as_ref().as_ref().unwrap()).unwrap()["state"]
    );
    coordinator.state.jobs.get_mut("job-1").unwrap().job_file = "not valid toml [".into();
    assert!(cache.publish(&mut coordinator.state, "fixture").jobs["job-1"].is_err());
    coordinator.state.jobs.remove("job-1");
    assert!(!cache
        .publish(&mut coordinator.state, "fixture")
        .jobs
        .contains_key("job-1"));
}

#[cfg(target_os = "linux")]
#[test]
fn compact_views_bound_owned_bytes_per_ended_job() {
    const ENDED: usize = 64;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut empty_cache = crate::jobs::ListViewCache::default();
    let before = crate::allocation_tests::start();
    let baseline = empty_cache.publish(&mut coordinator.state, "fixture");
    let fixed = before.finish();
    assert_eq!(baseline.jobs.len(), 1);

    crate::runner_use_tests::ended_jobs(&mut coordinator, ENDED, (60, 120));
    let mut cache = crate::jobs::ListViewCache::default();
    let before = crate::allocation_tests::start();
    let first = cache.publish(&mut coordinator.state, "fixture").jobs;
    let used = before.finish() - fixed;
    assert_eq!(first.len(), ENDED + 1);
    // Scale the original 5 MiB / 3,000 ended job bound, excluding the fixed cost.
    let bound = 5 * 1024 * 1024 * isize::try_from(ENDED).unwrap() / 3000;
    assert!((0..=bound).contains(&used), "cache added {used} bytes");
}
