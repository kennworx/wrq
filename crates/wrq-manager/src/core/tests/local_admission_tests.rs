use crate::{fixtures, service, Manager, SqliteStore};
use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};
use wrq_core::{HostConfig, JobId};
use wrq_runner::{Phase, Runner, RunnerConfig};

fn snapshot(root: &Path) -> Manager<SqliteStore> {
    let config = HostConfig::parse(
        "lend_tla_as_pool=true\n[cpus]\ntla=[4,5,6,7,8,9,10,11,12,13,14,15]\ngeneral=[16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31]\n[memory]\ntotal='64GiB'\nreserve='4GiB'\n[admit_by_load]\nenabled=true\nramp_max='1s'",
    ).unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        config,
        120_000,
    )
    .unwrap();
    let now = service::now();
    let grant = now - 120_000;
    for (id, cpus) in [
        ("tests-a", 4),
        ("tests-b", 4),
        ("lent-a", 4),
        ("lent-b", 4),
        ("dtest", 8),
    ] {
        let mut submission = fixtures::container_submission(id).unwrap();
        submission.lease = None;
        submission.job_file = submission
            .job_file
            .replace("cpus=1", &format!("cpus={cpus}"))
            .replace("128MiB", "8GiB");
        fixtures::submit(&mut coordinator, submission, now - 112_000).unwrap();
        if id != "dtest" {
            // A tests brake forces the two borrowers to start on the lent pool.
            let tests = if id.starts_with("lent") { 95.0 } else { 34.0 };
            service::observe_cpu_loads(&mut coordinator, readings(tests, 10.0), grant);
            let admission = coordinator.state.ledger.admit_next().unwrap();
            assert!(coordinator
                .state
                .ledger
                .confirm_pool_start(&admission.id, grant));
            assert_eq!(admission.tests_pool.unwrap().lent, id.starts_with("lent"));
            let job = coordinator.state.jobs.get_mut(id).unwrap();
            job.phase = Phase::Running;
            let cpu_millis = if id == "tests-a" { 2300 } else { 2400 };
            job.attempt = Some(
                serde_json::from_value(serde_json::json!({
                    "host": "fixture", "started_at":wrq_core::UnixMillis::from_millis(grant).to_utc_text().unwrap(), "memory_limit": 0,
                    "usage": {"cpu_millis": cpu_millis, "peak_cpu_millis": cpu_millis,
                              "memory": 0, "peak_memory": 0},
                    "steps": [], "diagnostics": []
                }))
                .unwrap(),
            );
        }
    }
    load(&mut coordinator, 34.0, 44.2);
    coordinator
}

fn load(coordinator: &mut Manager<SqliteStore>, tests: f64, lent: f64) {
    service::observe_cpu_loads(coordinator, readings(tests, lent), service::now());
}

fn readings(tests: f64, lent: f64) -> wrq_core::CpuLoads {
    (4..32)
        .map(|cpu| (cpu, [if cpu < 16 { lent } else { tests }; 2]))
        .collect()
}

#[test]
fn fitting_snapshot_admits_while_due_maintenance_cannot_start() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = snapshot(root.path());
    let numbers = coordinator
        .state
        .ledger
        .waiting_numbers(&JobId::new("dtest"), &[])
        .unwrap();
    assert_eq!(numbers.free_general, 8);
    assert_eq!(numbers.free_tla, 12);
    assert!(!numbers.waits_for_cpus && !numbers.waits_for_memory);
    let runner =
        Arc::new(Runner::open(root.path().join("attempts"), RunnerConfig::default()).unwrap());
    let (release, held) = std::sync::mpsc::channel::<()>();
    let stalled = std::thread::spawn(move || {
        let _released = held.recv_timeout(Duration::from_secs(3));
        anyhow::bail!("fixture released the stalled attempt call")
    });
    let mut tasks = BTreeMap::from([("tests-a".into(), stalled)]);
    let due = service::maintenance_due(
        &mut None,
        &mut wrq_runner::clock::std_instant(),
        Duration::ZERO,
        &mut crate::docker_retry::DockerRetry::default(),
        &mut coordinator,
    )
    .unwrap();
    assert!(due);
    // The invalid declaration is only read after the admission; don't launch a real attempt.
    coordinator.state.jobs.get_mut("dtest").unwrap().job_file = "[".into();
    service::tick_with_load(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut None,
        !due,
        Duration::from_secs(1),
        || readings(34.0, 44.2),
    )
    .unwrap();
    drop(release);
    tasks
        .remove("tests-a")
        .unwrap()
        .join()
        .unwrap()
        .unwrap_err();
    assert_eq!(
        coordinator.state.jobs["dtest"].phase,
        Phase::Running,
        "maintenance is only due, not running"
    );
    tasks.remove("dtest").unwrap().join().unwrap().unwrap_err();
    // Replace the original outstanding call with a slow start from the admission pass.
    let (release, held) = std::sync::mpsc::channel::<()>();
    tasks.insert(
        "dtest".into(),
        std::thread::spawn(move || {
            let _released = held.recv_timeout(Duration::from_secs(3));
            anyhow::bail!("fixture released the replacement start")
        }),
    );
    let mut next = fixtures::container_submission("next").unwrap();
    next.lease = None;
    fixtures::submit(&mut coordinator, next, service::now()).unwrap();
    coordinator.state.jobs.get_mut("next").unwrap().job_file = "[".into();
    let pass = |coordinator: &mut _, tasks: &mut _| {
        service::tick_with_load(
            coordinator,
            &runner,
            tasks,
            &mut None,
            !due,
            Duration::from_secs(1),
            || readings(34.0, 44.2),
        )
        .unwrap();
    };
    // The actual cancel calls fail reading state but leave the state files present,
    // so reaping the failures keeps each job in Stopping and eligible to retry.
    for id in ["lent-b", "lent-a"] {
        coordinator.state.jobs.get_mut(id).unwrap().phase = Phase::Stopping;
        let directory = runner.directory(id);
        std::fs::create_dir(&directory).unwrap();
        let attempts = directory.parent().unwrap();
        let _ = wrq_runner::SqliteAttemptDb::open(attempts).unwrap();
        let conn = rusqlite::Connection::open(attempts.join("attempts.sqlite")).unwrap();
        conn.execute(
            "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms) VALUES (?1, 'invalid', 0, 0, 0, 1)",
            [id],
        )
        .unwrap();
        pass(&mut coordinator, &mut tasks);
        assert_eq!(tasks.len(), 2, "only {id} and the outstanding start");
        wait_for_call(&tasks[id]);
    }
    pass(&mut coordinator, &mut tasks);
    assert_eq!(coordinator.state.jobs["next"].phase, Phase::Queued);
    assert_eq!(tasks.len(), 1, "failed cancellations must not be reissued");
    for id in ["lent-b", "lent-a"] {
        assert_eq!(coordinator.state.jobs[id].phase, Phase::Stopping);
        std::fs::remove_dir_all(runner.directory(id)).unwrap();
    }
    release.send(()).unwrap();
    wait_for_call(&tasks["dtest"]);
    pass(&mut coordinator, &mut tasks);
    let mut upkeep = None;
    service::start_upkeep(
        &coordinator,
        &runner,
        &mut upkeep,
        due,
        tasks.is_empty(),
        false,
    );
    upkeep.unwrap().join().unwrap().unwrap();
    service::tick_with_load(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut Some(wrq_runner::clock::std_instant()),
        true,
        Duration::MAX,
        || readings(34.0, 44.2),
    )
    .unwrap();
    assert_eq!(coordinator.state.jobs["next"].phase, Phase::Running);
    assert!(tasks.contains_key("lent-a") && tasks.contains_key("lent-b"));
    for task in tasks.into_values() {
        let _settled = task.join().unwrap();
    }
}

fn wait_for_call(task: &std::thread::JoinHandle<anyhow::Result<wrq_runner::Attempt>>) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !task.is_finished() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[expect(dead_code, reason = "helper for local admission assertions")]
fn assert_reason(coordinator: &mut Manager<SqliteStore>, expected: &str) {
    let http = crate::http::HttpServer::bind("127.0.0.1:0", &coordinator.root, "fixture").unwrap();
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
    assert_eq!(host["waiting"][0]["waiting_for"], expected);
    assert_eq!(host["waiting"][0]["why"], expected);
    let view = crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "fixture");
    let (direct, snapshot) = http
        .parity_detail_at(&coordinator.state, &view, "dtest", service::now())
        .unwrap();
    assert_eq!(direct["waiting_for"], expected);
    assert_eq!(snapshot["waiting_for"], expected);
    assert!(direct["build_waiting"].is_null());
    assert!(snapshot["build_waiting"].is_null());
    assert_eq!(view.waiting["dtest"][0].full, expected);
    let job = &coordinator.state.jobs["dtest"];
    let progress = view.queued_progress(job);
    assert_eq!(progress.waiting_for.as_deref(), Some(expected));
    assert_eq!(
        progress.describe().as_deref(),
        Some(format!("position 1, {expected}").as_str())
    );
    assert_eq!(
        progress.line(job, service::now()),
        format!("queued, position 1; {expected}")
    );
}

#[test]
fn reused_job_cache_hides_build_only_during_service_fence() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = snapshot(root.path());
    let build = "building image (1 m)";
    coordinator.state.jobs.get_mut("dtest").unwrap().progress = Some(crate::Progress {
        waiting_for: Some(build.into()),
        ..Default::default()
    });
    let mut cache = crate::jobs::ListViewCache::default();
    let http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    let first = cache.publish(&mut coordinator.state, "fixture");
    for fenced in [false, true, false] {
        let id = JobId::new("dtest");
        if fenced {
            coordinator.state.service_waits.insert(
                id,
                "Not building: waiting for maintenance (runner upkeep, 1 s)".into(),
            );
        } else {
            coordinator.state.service_waits.remove(&id);
        }
        let view = cache.publish(&mut coordinator.state, "fixture");
        assert!(Arc::ptr_eq(&first.jobs["dtest"], &view.jobs["dtest"]));
        let (_, detail) = http
            .parity_detail_at(&coordinator.state, &view, "dtest", service::now())
            .unwrap();
        let (_, list) = http
            .parity_jobs_at(&coordinator.state, &view, service::now())
            .unwrap();
        let row = list
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "dtest")
            .unwrap();
        let expected = (!fenced).then_some(build);
        assert_eq!(detail["build_waiting"].as_str(), expected);
        assert_eq!(row["build_waiting"].as_str(), expected);
    }
}

#[test]
fn queue_hold_stays_authoritative_during_service_fences() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = snapshot(root.path());
    coordinator
        .handle(&crate::Request::new("queue-hold"), service::now())
        .unwrap();
    coordinator.state.service_waits.insert(
        JobId::new("dtest"),
        "Not building: waiting for image cleanup (job image cleanup, 1 s)".into(),
    );
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
    let view = crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "fixture");
    let http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    let (direct, detail) = http
        .parity_detail_at(&coordinator.state, &view, "dtest", service::now())
        .unwrap();
    let progress = view.queued_progress(&coordinator.state.jobs["dtest"]);
    for reason in [
        host["waiting"][0]["why"].as_str().unwrap(),
        direct["waiting_for"].as_str().unwrap(),
        detail["waiting_for"].as_str().unwrap(),
        &view.waiting["dtest"][0].full,
        progress.waiting_for.as_deref().unwrap(),
    ] {
        assert!(reason.starts_with("queue held"), "{reason}");
    }
}

#[test]
fn saved_build_label_is_not_process_evidence_after_restart() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = snapshot(root.path());
    let config = coordinator.state.ledger.config().clone();
    coordinator.state.jobs.get_mut("dtest").unwrap().progress = Some(crate::Progress {
        waiting_for: Some("building image (1 m)".into()),
        ..Default::default()
    });
    coordinator.save_now(service::now(), "test").unwrap();
    drop(coordinator);
    let restored = Manager::open(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        config,
        120_000,
    )
    .unwrap();
    assert!(crate::image_admission::waiting(&restored.state.jobs["dtest"]).is_none());
}
