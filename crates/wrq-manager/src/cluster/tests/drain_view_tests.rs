use crate::{
    manager_tests::{submission, tla_submission},
    Manager, Request, SqliteStore, Store,
};
use wrq_runner::Phase;

const NOW: u64 = 10_000_000;

fn open(dir: &std::path::Path) -> Manager<SqliteStore> {
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4,5]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='20m'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.join("state.sqlite")).unwrap(),
        dir.into(),
        config,
        120_000,
    )
    .unwrap();
    coordinator.local_host = Some("fixture".into());
    coordinator
}

/// Submit a job (a container one with `timeout`, or the model check) and return its id.
fn submit(coordinator: &mut Manager<SqliteStore>, id: &str, timeout: Option<&str>) -> String {
    let mut submission = match timeout {
        Some(timeout) => {
            let mut submission = submission();
            submission.id = id.into();
            submission.job_file = submission.job_file.replace("5s", timeout);
            submission
        }
        None => tla_submission(),
    };
    submission.source.worktree = format!("/{id}");
    let id = submission.id.clone();
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    coordinator.handle(&request, 0).unwrap();
    id
}

/// Make the job run, its attempt having started `running_s` seconds before `NOW`.
fn start(coordinator: &mut Manager<SqliteStore>, id: &str, running_s: u64) {
    let attempt: wrq_runner::Attempt = serde_json::from_value(serde_json::json!({
        "id":id,"host":"fixture","project_name":"fixture","tree":".","compose":"compose.yml","service":"job",
        "source_project":"test","source_worktree":"/a","cpu_ids":[0],"memory_limit":134_217_728,
        "phase":"Running","outcome":null,"started_at":wrq_core::UnixMillis::from_millis(NOW - running_s * 1000).to_utc_text().unwrap(),"ended_at":null,"timeout":"5s","boot_id":"test",
        "outputs":[],"stop_reason":null,"cleaned":false,
        "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
        "last_output_at":null,"steps":[],"diagnostics":[],"log":[],"omitted":0,"seen":{}
    }))
    .unwrap();
    let job = coordinator.state.jobs.get_mut(id).unwrap();
    job.phase = Phase::Running;
    let mut status = crate::AttemptStatus::from(&attempt);
    status.timeout_ms = None; // Legacy observation: these tests exercise host-config fallbacks.
    job.attempt = Some(status);
}

#[test]
fn untimed_attempt_has_no_status_cap_or_finite_drain_bound() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = submit(&mut coordinator, "untimed", Some("1h"));
    let timed = submit(&mut coordinator, "timed", Some("1h"));
    start(&mut coordinator, &id, 10);
    start(&mut coordinator, &timed, 10);
    coordinator
        .state
        .jobs
        .get_mut(&id)
        .unwrap()
        .attempt
        .as_mut()
        .unwrap()
        .timeout_ms = Some(u64::MAX);
    let state = &coordinator.state;
    let detail = crate::http_views::job(state, &state.jobs[&id], "fixture", true).unwrap();
    assert!(detail["cap_s"].is_null());
    assert!(detail.get("enforced_cap_s").is_none());
    let drain = state.drain_view(NOW).unwrap();
    assert_eq!(drain.idle_in_s, 0);
    assert_eq!(drain.jobs.iter().find(|job| job.id == id).unwrap().cap_s, 0);
    assert_eq!(
        crate::drain_view::DrainSnapshot::capture(state)
            .unwrap()
            .at(wrq_core::UnixMillis::from_millis(NOW))
            .idle_in_s,
        0
    );
}

#[test]
fn the_drain_lists_the_running_jobs_with_their_time_left_longest_first() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let container = submit(&mut coordinator, "job-1", Some("45m"));
    let model = submit(&mut coordinator, "", None);
    submit(&mut coordinator, "job-2", Some("45m"));
    submit(&mut coordinator, "job-3", Some("45m"));
    start(&mut coordinator, &container, 300);
    // A resumed model check counts the running time of its earlier attempts against its cap.
    start(&mut coordinator, &model, 120);
    coordinator
        .state
        .jobs
        .get_mut(&model)
        .unwrap()
        .prior_running_ms = 600_000;
    // A frozen job does not run; a queued one has not started.
    start(&mut coordinator, "job-2", 60);
    coordinator.state.jobs.get_mut("job-2").unwrap().frozen = true;

    let drain = coordinator.state.drain_view(NOW).unwrap();
    let rows: Vec<_> = drain
        .jobs
        .iter()
        .map(|job| (job.id.as_str(), job.running_s, job.cap_s, job.left_s))
        .collect();
    assert_eq!(
        rows,
        [
            (container.as_str(), 300, 2700, 2400),
            (model.as_str(), 720, 1200, 480)
        ]
    );
    assert_eq!(drain.jobs[0].name, "gate");
    assert_eq!(drain.jobs[0].host, "fixture");
    assert_eq!(drain.idle_in_s, 2400);
}

#[test]
fn drain_snapshot_builds_estimate_timing_from_recent_named_durations() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = submit(&mut coordinator, "job-1", Some("45m"));
    start(&mut coordinator, &id, 200);
    for _ in 0..20 {
        coordinator.state.duration_history.record("gate", 580);
    }
    let snapshot = crate::drain_view::DrainSnapshot::capture(&coordinator.state).unwrap();
    let timings = snapshot.estimate_timings(
        wrq_core::UnixMillis::from_millis(NOW),
        &coordinator.state.duration_history,
    );
    assert_eq!(timings.len(), 1);
    assert_eq!(timings[0].name, "gate");
    assert_eq!(timings[0].elapsed_secs, 200);
    assert_eq!(timings[0].cap_secs, Some(2700));
    assert_eq!(timings[0].durations_secs, vec![580; 20]);
}

#[test]
fn published_drain_matches_live_view_at_each_time() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let idle = crate::drain_view::DrainSnapshot::capture(&coordinator.state).unwrap();
    assert_eq!(
        idle.at(wrq_core::UnixMillis::from_millis(NOW)),
        coordinator.state.drain_view(NOW).unwrap()
    );
    let id = submit(&mut coordinator, "job-1", Some("45m"));
    let model = submit(&mut coordinator, "", None);
    let frozen = submit(&mut coordinator, "job-2", Some("5m"));
    submit(&mut coordinator, "job-3", Some("5m"));
    start(&mut coordinator, &id, 60);
    start(&mut coordinator, &model, 120);
    start(&mut coordinator, &frozen, 30);
    coordinator
        .state
        .jobs
        .get_mut(&id)
        .unwrap()
        .prior_running_ms = 1234;
    coordinator
        .state
        .jobs
        .get_mut(&model)
        .unwrap()
        .prior_running_ms = 600_000;
    coordinator.state.jobs.get_mut(&frozen).unwrap().frozen = true;
    let snapshot = crate::drain_view::DrainSnapshot::capture(&coordinator.state).unwrap();
    for now in [0, NOW, NOW + 999, NOW + 10_000_000] {
        assert_eq!(
            snapshot.at(wrq_core::UnixMillis::from_millis(now)),
            coordinator.state.drain_view(now).unwrap()
        );
    }
    coordinator.state.jobs.get_mut(&id).unwrap().job_file = "invalid".into();
    assert!(crate::drain_view::DrainSnapshot::capture(&coordinator.state).is_err());
}

#[test]
fn published_queue_matches_loop_after_config_reload_on_mixed_state() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let running = submit(&mut coordinator, "job-1", Some("45m"));
    let model = submit(&mut coordinator, "", None);
    submit(&mut coordinator, "job-2", Some("5m"));
    let held = submit(&mut coordinator, "job-3", Some("5m"));
    let ended = submit(&mut coordinator, "job-4", Some("5m"));
    start(&mut coordinator, &running, 60);
    start(&mut coordinator, &model, 120);
    coordinator.state.jobs.get_mut(&held).unwrap().held = Some("waiting for review".into());
    coordinator.state.jobs.get_mut(&ended).unwrap().phase = Phase::Ended;
    coordinator.state.set_queue_hold(Some(wrq_core::QueueHold {
        since: wrq_core::UnixMillis::from_millis(1234),
        reason: "maintenance".into(),
    }));
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", dir.path(), "fixture").unwrap();
    for reload in [false, true] {
        if reload {
            let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4,5]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='35m'\n[tla]\ntlx_rev='abc'").unwrap();
            coordinator.state.ledger.reload(config);
        }
        http.publish_list_snapshot(&mut coordinator);
        for now in [NOW, NOW + 12_345] {
            let actual = http.snapshot_queue_at(now).unwrap();
            let expected = coordinator
                .queue_status(&Request::new("queue-status"), now)
                .unwrap();
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap()
            );
        }
    }
}

#[test]
fn a_job_past_its_cap_has_no_time_left_and_an_idle_queue_has_nothing_to_wait_for() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let idle = coordinator.state.drain_view(NOW).unwrap();
    assert_eq!((idle.jobs.len(), idle.idle_in_s), (0, 0));
    let id = submit(&mut coordinator, "job-1", Some("45m"));
    start(&mut coordinator, &id, 3000);
    let drain = coordinator.state.drain_view(NOW).unwrap();
    assert_eq!((drain.jobs[0].left_s, drain.idle_in_s), (0, 0));
}

#[test]
fn snapshot_queue_status_matches_loop_after_reload() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let container = submit(&mut coordinator, "container", Some("45m"));
    let model = submit(&mut coordinator, "model", None);
    submit(&mut coordinator, "waiting", Some("45m"));
    submit(&mut coordinator, "held", Some("45m"));
    submit(&mut coordinator, "frozen", Some("45m"));
    submit(&mut coordinator, "ended", Some("45m"));
    start(&mut coordinator, &container, 300);
    start(&mut coordinator, &model, 120);
    coordinator
        .state
        .jobs
        .get_mut(&model)
        .unwrap()
        .prior_running_ms = 600_000;
    coordinator.state.jobs.get_mut("held").unwrap().held = Some("test".into());
    start(&mut coordinator, "frozen", 60);
    coordinator.state.jobs.get_mut("frozen").unwrap().frozen = true;
    coordinator.state.jobs.get_mut("ended").unwrap().phase = Phase::Ended;
    let mut cache = crate::jobs::ListViewCache::default();
    for reload in [false, true] {
        if reload {
            let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4,5]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='5m'\n[tla]\ntlx_rev='abc'").unwrap();
            coordinator.state.ledger.reload(config);
        }
        for held in [false, true] {
            coordinator
                .state
                .set_queue_hold(held.then(|| wrq_core::QueueHold {
                    since: wrq_core::UnixMillis::from_millis(NOW),
                    reason: "test".into(),
                }));
            let snapshot = cache.publish(&mut coordinator.state, "fixture");
            for now in [NOW, NOW + 10_000] {
                let request = Request::new("queue-status");
                let expected = coordinator.handle(&request, now).unwrap();
                let actual =
                    crate::drain_view::queue_status_from_snapshot(&snapshot, &request, now)
                        .unwrap();
                assert_eq!(
                    serde_json::to_value(actual).unwrap(),
                    serde_json::to_value(expected).unwrap()
                );
            }
        }
    }
}

#[test]
fn snapshot_queue_status_matches_held_pool_host_cap() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let model = submit(&mut coordinator, "model", None);
    start(&mut coordinator, &model, 120);
    coordinator.state.jobs.get_mut(&model).unwrap().host = Some("0".into());
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='5m'\n[tla]\ntlx_rev='abc'").unwrap();
    pool.hosts.get_mut("0").unwrap().ledger.reload(config);
    coordinator.state.pool = Some(pool);
    coordinator.state.set_queue_hold(Some(wrq_core::QueueHold {
        since: wrq_core::UnixMillis::from_millis(NOW),
        reason: "pool hold".into(),
    }));
    let mut cache = crate::jobs::ListViewCache::default();
    let snapshot = cache.publish(&mut coordinator.state, "fixture");
    let request = Request::new("queue-status");
    for now in [NOW, NOW + 10_000] {
        let expected = coordinator.handle(&request, now).unwrap();
        let actual =
            crate::drain_view::queue_status_from_snapshot(&snapshot, &request, now).unwrap();
        assert_eq!(actual.queue_hold.as_ref().unwrap().reason, "pool hold");
        assert_eq!(actual.drain.as_ref().unwrap().jobs[0].cap_s, 300);
        assert_eq!(
            serde_json::to_value(actual).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
    }
}

#[test]
fn socket_queue_status_answers_snapshot_while_loop_blocked() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::Duration;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let container = submit(&mut coordinator, "container", Some("45m"));
    let model = submit(&mut coordinator, "model", None);
    submit(&mut coordinator, "waiting", Some("45m"));
    submit(&mut coordinator, "held", Some("45m"));
    submit(&mut coordinator, "frozen", Some("45m"));
    submit(&mut coordinator, "ended", Some("45m"));
    for id in [&container, &model, &"frozen".to_owned()] {
        start(&mut coordinator, id, 60);
        coordinator
            .state
            .jobs
            .get_mut(id)
            .unwrap()
            .attempt
            .as_mut()
            .unwrap()
            .started_ms = crate::service::now() + 100_000;
    }
    coordinator.state.jobs.get_mut("held").unwrap().held = Some("held".into());
    coordinator.state.jobs.get_mut("frozen").unwrap().frozen = true;
    coordinator.state.jobs.get_mut("ended").unwrap().phase = Phase::Ended;
    coordinator.recovering = Some(3);
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::with_snapshots(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
    );
    for held in [false, true] {
        coordinator
            .state
            .set_queue_hold(held.then(|| wrq_core::QueueHold {
                since: wrq_core::UnixMillis::from_millis(7),
                reason: "test".into(),
            }));
        crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
        let request = Request::new("queue-status");
        let mut expected = coordinator.handle(&request, crate::service::now()).unwrap();
        expected.recovering = coordinator.recovering;
        let mut socket = UnixStream::connect(&path).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        writeln!(
            socket,
            "queue-status\n{}",
            serde_json::to_string(&request).unwrap()
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(socket).read_line(&mut line).unwrap();
        let actual: crate::Response = serde_json::from_str(&line).unwrap();
        assert_eq!(
            serde_json::to_value(actual).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
        acceptor.receive.try_recv().unwrap_err();
    }
    let mut request = Request::new("queue-status");
    request.version = 0;
    let expected_error = coordinator
        .handle(&request, crate::service::now())
        .unwrap_err()
        .to_string();
    let mut socket = UnixStream::connect(&path).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    writeln!(
        socket,
        "queue-status\n{}",
        serde_json::to_string(&request).unwrap()
    )
    .unwrap();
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
fn queue_status_answers_the_hold_and_the_drain() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = submit(&mut coordinator, "job-1", Some("45m"));
    let free = coordinator
        .handle(&Request::new("queue-status"), NOW)
        .unwrap();
    assert!(free.queue_hold.is_none() && free.drain.unwrap().jobs.is_empty());
    coordinator
        .handle(&Request::new("queue-hold"), NOW)
        .unwrap();
    start(&mut coordinator, &id, 60);
    let held = coordinator
        .handle(&Request::new("queue-status"), NOW)
        .unwrap();
    assert_eq!(
        held.queue_hold.map(|hold| hold.since.as_millis()),
        Some(NOW)
    );
    // Asking never changes the hold.
    assert!(coordinator.state.queue_hold().is_some());
    let drain = held.drain.unwrap();
    assert_eq!((drain.jobs.len(), drain.idle_in_s), (1, 2640));
}

#[test]
fn client_queue_status_contract_matches_exec_response() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = submit(&mut coordinator, "job-1", Some("45m"));
    for held in [false, true] {
        if held {
            coordinator
                .handle(&Request::new("queue-hold"), NOW)
                .unwrap();
            start(&mut coordinator, &id, 60);
        }
        let reply = coordinator
            .handle(&Request::new("queue-status"), NOW)
            .unwrap();
        let json = serde_json::to_value(reply).unwrap();
        let generated: wrq_api::types::ClientQueueStatus =
            serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(generated).unwrap(), json);
    }
}

#[test]
fn queue_status_is_a_read_that_saves_and_clones_nothing() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    // A hold that only the memory has: a request that saved the state would store it.
    coordinator.state.set_queue_hold(Some(wrq_core::QueueHold {
        since: wrq_core::UnixMillis::from_millis(7),
        reason: "memory only".into(),
    }));
    let reply = coordinator
        .handle(&Request::new("queue-status"), NOW)
        .unwrap();
    assert_eq!(reply.queue_hold.map(|hold| hold.since.as_millis()), Some(7));
    assert_eq!(reply.version, wrq_core::PROTOCOL_VERSION);
    let stored = coordinator.store.load().unwrap();
    assert!(
        stored.is_none_or(|stored| stored.queue_hold().is_none()),
        "a read leaves the stored state alone"
    );
    // An older client's request is refused with the clear message, as every other verb is.
    let mut older = Request::new("queue-status");
    older.version = wrq_core::PROTOCOL_VERSION - 1;
    assert_eq!(
        coordinator.handle(&older, NOW).unwrap_err().to_string(),
        format!(
            "protocol mismatch: client {}, coordinator {}; update the client to protocol {}",
            older.version,
            wrq_core::PROTOCOL_VERSION,
            wrq_core::PROTOCOL_VERSION
        )
    );
}
