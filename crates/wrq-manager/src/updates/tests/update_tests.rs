use crate::update_check::tests::{fixture, HEAD, OLD_VERSION};
use crate::{ArchiveLimits, Request};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use wrq_runner::Phase;

impl super::Updates {
    fn tick(&mut self, root: &Path, config: Option<&wrq_core::UpdateConfig>, running: &str) {
        self.tick_at(root, config, running, wrq_runner::clock::std_instant());
    }

    pub(crate) fn join_check(&mut self) {
        self.in_flight.take().unwrap().join().unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn update_check_timer_collects_result_without_restarting_before_interval() {
    let (dir, server, config) = fixture();
    drop(server);
    let mut updates = super::Updates::default();
    updates.tick(dir.path(), None, "legacy");
    assert!(updates.in_flight.is_none());
    updates.tick(dir.path(), Some(&config), "legacy");
    updates.join_check();
    let last_tick = Duration::from_millis(1);
    tokio::time::advance(Duration::from_secs(config.interval_secs.get()) - last_tick).await;
    updates.tick(dir.path(), Some(&config), "legacy");
    assert!(updates.in_flight.is_none());
    tokio::time::advance(last_tick).await;
    updates.tick(dir.path(), Some(&config), "legacy");
    updates.join_check();
}

#[test]
fn release_names_floor_epoch_millis_to_utc_seconds() {
    let at = wrq_core::UnixMillis::from_millis(86_400_999);
    assert_eq!(
        super::release_version("2.3.4", "abcdef01", at),
        "2.3.4-abcdef0-19700102T000000Z"
    );
}

#[test]
fn update_hold_survives_restart_and_blocks_the_timer() {
    let (dir, _server, config) = fixture();
    super::set_hold(dir.path(), true).unwrap();
    let mut updates = super::Updates::default();
    updates.tick(dir.path(), Some(&config), OLD_VERSION);
    assert!(super::held(dir.path()).unwrap());
    assert!(updates.in_flight.is_none());
    super::set_hold(dir.path(), false).unwrap();
    assert!(!super::held(dir.path()).unwrap());
    super::set_hold(dir.path(), false).unwrap(); // Repeated unhold is harmless.
    std::fs::create_dir(dir.path().join("update-hold")).unwrap();
    let error = super::set_hold(dir.path(), false).unwrap_err();
    assert_ne!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn update_check_delayed_forge_leaves_service_responsive() {
    let _engine = wrq_runner::MockEngine::install();
    let (dir, server, update) = fixture();
    let root = dir.path().canonicalize().unwrap();
    let mut config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1MiB'\nmin_free_percent=0",
    ).unwrap();
    config.update = Some(update);
    // Nextest gives the service its own environment for this test.
    std::env::set_var("WRQ_VERSION", OLD_VERSION);
    let http = crate::http::HttpServer::bind("127.0.0.1:0", &root, "local").unwrap();
    let base = format!("http://{}", http.address());
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let (entered, ready) = mpsc::channel();
    let (release, resume) = mpsc::channel::<()>();
    let (tree_entered, tree_ready) = mpsc::channel();
    let (tree_release, tree_resume) = mpsc::channel();
    thread::scope(|scope| {
        let forge = scope.spawn(move || {
            let branch = server
                .recv_timeout(Duration::from_secs(4))
                .unwrap()
                .unwrap();
            let (resp, chunks) = wrq_runner::test_http::Response::streaming(200);
            branch.respond(resp).unwrap();
            entered.send(()).unwrap();
            // Keep the read timeout from releasing the checked service by itself.
            while resume.recv_timeout(Duration::from_millis(50))
                == Err(mpsc::RecvTimeoutError::Timeout)
            {
                let _ = chunks.send(axum::body::Bytes::from_static(b" "));
            }
            let body = format!(r#"{{"commit":{{"id":"{HEAD}"}}}}"#);
            let _ = chunks.send(axum::body::Bytes::from(body));
            drop(chunks);
            server
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap()
                .respond(wrq_runner::test_http::Response::from_string("{}"))
                .unwrap();
            let tree = server.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
            assert!(tree.url().ends_with(&format!("/git/trees/{HEAD}")));
            tree_entered.send(()).unwrap();
            let _released = tree_resume.recv_timeout(Duration::from_secs(2));
            tree.respond(wrq_runner::test_http::Response::from_string("{}")).unwrap();
            for _ in 0..3 {
                forge_json(&server, serde_json::json!({"commit": {"id": HEAD}}));
                forge_json(&server, serde_json::json!({"sha": HEAD, "statuses": [{"context": "gate/main", "status": "failure"}]}));
            }
            forge_json(&server, serde_json::json!({"sha": HEAD, "tree": [{"path": "Cargo.toml", "type": "blob", "sha": HEAD, "size": 38}]}));
            use base64::{engine::general_purpose::STANDARD, Engine};
            forge_json(&server, serde_json::json!({"content": STANDARD.encode("[workspace.package]\nversion = '2.3.4'\n")}));
            forge_json(&server, serde_json::json!({"commit": {"id": HEAD}}));
            forge_json(&server, serde_json::json!({"sha": HEAD, "statuses": [{"context": "gate/main", "status": "success"}]}));
        });
        let service = scope.spawn(|| {
            crate::service::serve_inner_with_poll(
                &root,
                config,
                wrq_runner::RunnerConfig::default(),
                120_000,
                ArchiveLimits::default(),
                Duration::from_secs(180),
                &stop,
                None,
                Some(http),
                50,
                None,
                None,
                None,
            )
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ready.recv_timeout(Duration::from_secs(4)).unwrap();
            let agent = ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(2))
                .build();
            let url = format!("{base}/api/v1/client/update");
            let response = agent.get(&url).call().unwrap().into_string().unwrap();
            let status: wrq_api::types::UpdateStatus = serde_json::from_str(&response).unwrap();
            assert_eq!(status.current, OLD_VERSION);
            assert!(!status.held);
            let progress = agent
                .get(&format!("{url}/progress?version=missing"))
                .call()
                .unwrap()
                .into_string()
                .unwrap();
            assert_eq!(
                serde_json::from_str::<wrq_api::types::UpdateProgress>(&progress)
                    .unwrap()
                    .state,
                "unknown"
            );
            for (verb, message) in [
                ("hold", "automatic updates held"),
                ("unhold", "automatic updates released"),
            ] {
                let answer = agent
                    .post(&url)
                    .set("Content-Type", "application/json")
                    .send_string(&format!(r#"{{"verb":"{verb}"}}"#))
                    .unwrap()
                    .into_string()
                    .unwrap();
                assert_eq!(
                    serde_json::from_str::<wrq_api::types::UpdateReply>(&answer)
                        .unwrap()
                        .message,
                    message
                );
            }
            release.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let reply: wrq_api::types::UpdateStatus =
                    serde_json::from_reader(agent.get(&url).call().unwrap().into_reader()).unwrap();
                assert_eq!(reply.configured, Some(true));
                assert_eq!(reply.autoupdate, Some(false));
                if reply.check.is_some() {
                    break;
                }
                assert!(Instant::now() < deadline, "scheduled check did not settle");
                wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
            }
            let build = || {
                agent
                    .post(&url)
                    .set("Content-Type", "application/json")
                    .send_string(&format!(
                        r#"{{"verb":"build","commit":"{HEAD}","allow_unverified":true}}"#
                    ))
            };
            let refusal = thread::scope(|scope| {
                let lookup = scope.spawn(build);
                tree_ready.recv_timeout(Duration::from_secs(2)).unwrap();
                let attempts = (0..4).map(|_| scope.spawn(build)).collect::<Vec<_>>();
                for attempt in attempts {
                    let ureq::Error::Status(400, reply) = attempt.join().unwrap().unwrap_err()
                    else {
                        panic!("expected busy build refusal")
                    };
                    assert!(reply
                        .into_string()
                        .unwrap()
                        .contains("lookup already in progress"));
                }
                agent.get(&url).call().unwrap();
                exercise_queue(&root, &agent, &base, || tree_release.send(()).unwrap());
                let ureq::Error::Status(400, reply) = lookup.join().unwrap().unwrap_err() else {
                    panic!("expected candidate version refusal")
                };
                reply
            });
            let reply: crate::Response = serde_json::from_reader(refusal.into_reader()).unwrap();
            assert!(reply
                .error
                .unwrap()
                .contains("cannot read workspace package version"));
            let ureq::Error::Status(400, refusal) = agent
                .post(&url)
                .set("Content-Type", "application/json")
                .send_string(r#"{"verb":"apply"}"#)
                .unwrap_err()
            else {
                panic!("expected image-only apply refusal")
            };
            assert!(refusal
                .into_string()
                .unwrap()
                .contains("bootstrap it with `just runner-deploy`"));
            assert_http_build(&agent, &url);
        }));
        stop.store(true, Ordering::Relaxed);
        drop(release);
        service.join().unwrap().unwrap();
        forge.join().unwrap();
        result.unwrap();
    });
}

#[test]
fn update_progress_reads_active_slots_and_history() {
    let (dir, _server, mut config) = fixture();
    let store = crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    config.repository = "https://forge.invalid/owner/wrq".into();
    let version = super::request_build(dir.path(), &config, HEAD, "2.3.4").unwrap();
    assert!(version.starts_with(&format!("2.3.4-{}-", &HEAD[..7])) && !version.contains("-g"));
    let read = |version| crate::update_status::read(dir.path(), version, &[]).unwrap();
    assert_eq!(read(None)["builds"][0]["state"], "pending");
    store
        .record_runner_version(&crate::VersionRecord {
            version: version.clone(),
            build_failure: Some("build failed".into()),
            build_started_ms: Some(1_000),
            build_finished_ms: Some(4_000),
            ledger_schema: Some(crate::LEDGER_SCHEMA),
            ..Default::default()
        })
        .unwrap();
    let failed = read(Some(&version));
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["has_job"], false);
    assert_eq!(failed["elapsed_ms"], 3_000);
    assert_eq!(failed["schema_changing"], false);
    store
        .record_runner_version(&crate::VersionRecord {
            version: "0.1.0-1".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(read(Some("0.1.0-1"))["state"], "recorded");
    let failed_version = format!("2.3.4-{}-20261216T000001Z", "b".repeat(7));
    store
        .record_runner_version(&crate::VersionRecord {
            version: failed_version.clone(),
            build_failure: Some("fetch failed".into()),
            ..Default::default()
        })
        .unwrap();
    let retry = crate::VersionBuild::new(
        &config.repository,
        &config.branch,
        &"b".repeat(40),
        &failed_version,
        crate::Trigger::Api,
    )
    .unwrap();
    let queue = crate::VersionBuildQueue::new(&store, dir.path());
    assert_eq!(queue.request_version(retry).unwrap(), failed_version);
    assert_eq!(
        queue.builds().unwrap().len(),
        1,
        "same identity must not be queued again"
    );
    assert_eq!(read(None)["history"].as_array().unwrap().len(), 3);
}

#[test]
fn update_progress_preserves_saturated_numeric_elapsed_millis() {
    let (dir, _, _) = fixture();
    let store = crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let version = "2.3.4";
    for (started, finished, elapsed) in [(1_000, 999, 0), (0, u64::MAX, u64::MAX)] {
        store
            .record_runner_version(&crate::VersionRecord {
                version: version.into(),
                build_started_ms: Some(started),
                build_finished_ms: Some(finished),
                ..Default::default()
            })
            .unwrap();
        let progress = crate::update_status::read(dir.path(), Some(version), &[]).unwrap();
        assert_eq!(progress["elapsed_ms"].as_u64(), Some(elapsed));
    }
}

#[test]
fn latest_failed_build_uses_finish_time_and_live_job_availability() {
    let (dir, _, _) = fixture();
    let root = dir.path();
    let store = crate::SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let (mut job, _) = crate::runner_service_tests::submitted(root);
    job.id = crate::version_build::job_id("failed");
    let keep = |record| store.record_runner_version(&record).unwrap();
    keep(crate::VersionRecord {
        version: "older".into(),
        build_finished_ms: Some(10),
        applied_ms: Some(u64::MAX),
        ..Default::default()
    });
    keep(crate::VersionRecord {
        version: "failed".into(),
        build_finished_ms: Some(u64::MAX - 2),
        build_failure: Some("linker failed".into()),
        job_id: Some(job.id.clone()),
        ..Default::default()
    });
    let read = |jobs: &[_]| crate::update_status::read(root, None, jobs).unwrap();
    let status = read(&[]);
    assert_eq!(status["history"][0]["version"], "older");
    let failure = &status["latest_failed_build"];
    assert_eq!(failure["version"], "failed");
    assert_eq!(failure["detail"], "linker failed");
    assert_eq!(failure["has_job"], false);
    assert_eq!(
        read(&[std::sync::Arc::new(job)])["latest_failed_build"]["has_job"],
        true
    );
    keep(crate::VersionRecord {
        version: "newer".into(),
        build_finished_ms: Some(u64::MAX - 1),
        ..Default::default()
    });
    assert!(read(&[])["latest_failed_build"].is_null());
}

#[test]
fn update_progress_does_not_report_unknown_when_superseded_history_is_unreadable() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let store = crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    store
        .version_build_db()
        .execute_batch("DROP TABLE runner_version_superseded")
        .unwrap();
    let error = crate::update_status::read(dir.path(), Some(OLD_VERSION), &[]).unwrap_err();
    assert!(error.to_string().contains("runner_version_superseded"));
}

#[test]
fn update_progress_distinguishes_superseded_after_reopen() {
    let (dir, _, mut config) = fixture();
    config.repository = "https://forge.invalid/owner/wrq".into();
    let store = crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    store
        .version_build_db()
        .execute_batch(
            "WITH RECURSIVE seq(i) AS (VALUES (0) UNION ALL SELECT i + 1 FROM seq WHERE i < 199)
             INSERT INTO runner_version_superseded (version) SELECT 'old-' || i FROM seq;",
        )
        .unwrap();
    drop(store);
    let request =
        |commit: &str| super::request_build(dir.path(), &config, commit, "2.3.4").unwrap();
    request(HEAD);
    let displaced = request(&"b".repeat(40));
    request(&"c".repeat(40));
    let progress = crate::update_status::read(dir.path(), Some(&displaced), &[]).unwrap();
    assert_eq!(progress["state"], "superseded");
    let store = crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let queue = crate::VersionBuildQueue::new(&store, dir.path());
    assert!(!queue.superseded("old-0").unwrap());
    assert!(queue.superseded("old-1").unwrap());
    let retry = crate::VersionBuild::new(
        &config.repository,
        &config.branch,
        &"b".repeat(40),
        &displaced,
        crate::Trigger::Api,
    )
    .unwrap();
    assert_eq!(queue.request_version(retry).unwrap(), displaced);
    assert!(queue
        .builds()
        .unwrap()
        .iter()
        .all(|(version, _)| version != &displaced));
}

#[test]
fn update_progress_requires_published_files_and_marker() {
    use std::{fs, os::unix::fs::PermissionsExt, sync::Arc};
    let (dir, _, mut config) = fixture();
    let root = dir.path();
    let store = crate::SqliteStore::open(&root.join("state.sqlite")).unwrap();
    config.repository = "https://forge.invalid/owner/wrq".into();
    let version = super::request_build(root, &config, HEAD, "2.3.4").unwrap();
    let (mut job, _) = crate::runner_service_tests::submitted(root);
    job.id = crate::version_build::job_id(&version);
    job.attempt = Some(crate::AttemptStatus::from(
        &crate::level_facts_tests::attempt_after(&job.id, 0, &[]),
    ));
    let started = job.attempt.as_ref().unwrap().started_ms;
    job.phase = Phase::Running;
    let running =
        crate::update_status::read(root, Some(&version), &[Arc::new(job.clone())]).unwrap();
    assert_eq!(running["state"], "Running");
    assert!(running["elapsed_ms"].is_u64());
    assert_eq!(running["has_job"], true);
    job.phase = Phase::Ended;
    job.ended_ms = Some(started + 2_000);
    job.outcome = Some(wrq_runner::Outcome::Passed);
    let jobs = [Arc::new(job)];
    assert_eq!(
        crate::update_status::read(root, Some(&version), &jobs).unwrap()["elapsed_ms"],
        2_000
    );
    let state =
        || crate::update_status::read(root, Some(&version), &jobs).unwrap()["state"].clone();
    assert_eq!(state(), "passed");
    let stage = root.join("versions").join(&version);
    fs::create_dir_all(stage.join("ui")).unwrap();
    fs::write(stage.join("ui/index.html"), "<!doctype html>").unwrap();
    fs::write(stage.join("wrq"), "binary").unwrap();
    fs::set_permissions(stage.join("wrq"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        stage.join("manifest.toml"),
        format!(
            "version = {version:?}\nprotocol = 5\nledger_schema = {}\n",
            crate::LEDGER_SCHEMA
        ),
    )
    .unwrap();
    assert_eq!(
        state(),
        "passed",
        "a complete directory is not itself a staged version"
    );
    fs::write(
        stage.join(crate::switch::FAILED),
        "staged: not yet applied\n",
    )
    .unwrap();
    assert_eq!(
        state(),
        "staged",
        "publication still counts without a history record"
    );
    assert!(store.runner_version(&version).unwrap().is_none());
}

fn forge_json(server: &wrq_runner::test_http::Server, value: serde_json::Value) {
    server
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .unwrap()
        .respond(wrq_runner::test_http::Response::from_string(
            value.to_string(),
        ))
        .unwrap();
}

fn assert_http_build(agent: &ureq::Agent, url: &str) {
    let post = |body: &str| {
        agent
            .post(url)
            .set("Content-Type", "application/json")
            .send_string(body)
    };
    let check: wrq_api::types::UpdateReply =
        serde_json::from_reader(post(r#"{"verb":"check"}"#).unwrap().into_reader()).unwrap();
    assert!(check.message.contains("gate red"));
    let ureq::Error::Status(400, refusal) = post(r#"{"verb":"build"}"#).unwrap_err() else {
        panic!("expected red gate refusal")
    };
    assert!(refusal.into_string().unwrap().contains("gate red"));
    let build: wrq_api::types::UpdateReply = serde_json::from_reader(
        post(r#"{"verb":"build","allow_unverified":true}"#)
            .unwrap()
            .into_reader(),
    )
    .unwrap();
    assert!(build.version.unwrap().starts_with("2.3.4-"));
    let ureq::Error::Status(400, refusal) = post(&format!(
        r#"{{"verb":"build","expected_commit":"{}"}}"#,
        "f".repeat(40)
    ))
    .unwrap_err() else {
        panic!("expected changed head refusal")
    };
    assert!(refusal
        .into_string()
        .unwrap()
        .contains("checked head changed"));
}

#[test]
fn update_build_requires_gate_or_override() {
    use crate::update_check::{Check, Gate};
    let red = Check::Newer {
        commit: HEAD.into(),
        gate: Gate::Red,
    };
    assert!(super::select_commit(None, &red, false)
        .unwrap_err()
        .to_string()
        .contains("gate red"));
    assert_eq!(super::select_commit(None, &red, true).unwrap(), HEAD);
    assert!(super::select_commit(Some(HEAD), &red, false).is_err());
    assert!(super::select_commit(Some("invalid"), &red, true).is_err());
    assert_eq!(
        super::select_commit(Some(HEAD), &Check::UpToDate, true).unwrap(),
        HEAD
    );
    assert!(super::select_commit(None, &Check::UpToDate, false).is_err());
}

fn exercise_queue(root: &Path, agent: &ureq::Agent, base: &str, renewed_hook: impl FnOnce()) {
    let mut submit = Request::new("submit");
    let mut job = crate::fixtures::container_submission("leased").unwrap();
    job.archive = crate::archive_tests::archive_files(&[(
        "compose.yml",
        "services: {job: {image: 'alpine:3.20', command: ['sleep', '300']}}\n",
    )]);
    let worktree = job.source.worktree.clone();
    submit.submission = Some(job);
    let id = call(root, &submit).jobs.pop().unwrap().id;
    let mut status = Request::new("status");
    status.id = Some(id.clone());
    let start = Instant::now();
    let before = loop {
        let job = call(root, &status).jobs.pop().unwrap();
        if job.attempt.is_some() && job.phase == Phase::Running {
            break job.lease_until;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "job did not start while Forge was held"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    };
    agent
        .post(&format!("{base}/api/v1/client/lease"))
        .query("id", &id)
        .query("worktree", &worktree)
        .set("X-Wrq-Lease", "secret")
        .call()
        .unwrap();
    let renewed = call(root, &status).jobs.pop().unwrap().lease_until;
    assert!(renewed > before, "foreground lease did not advance");
    renewed_hook();
    let mut cancel = Request::new("cancel");
    cancel.id = Some(id);
    call(root, &cancel);
    let cancelled = Instant::now();
    while call(root, &status).jobs.pop().unwrap().phase != Phase::Ended {
        assert!(
            cancelled.elapsed() < Duration::from_secs(3),
            "cancel did not settle"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
}

fn call(root: &Path, request: &Request) -> crate::Response {
    let mut socket = UnixStream::connect(root.join("coordinator.sock")).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    writeln!(
        socket,
        "{}\n{}",
        request.verb,
        serde_json::to_string(request).unwrap()
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).unwrap();
    let response: crate::Response = serde_json::from_str(&line).unwrap();
    assert!(
        response.error.is_none(),
        "{}: {:?}",
        request.verb,
        response.error
    );
    response
}
