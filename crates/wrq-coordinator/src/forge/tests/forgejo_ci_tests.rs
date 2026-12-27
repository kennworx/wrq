use crate::forgejo::WaitingJob;
use crate::forgejo_ci::{poll_all, prepare, CiPoller, FORGET_AFTER_MS};
use crate::forgejo_job::{ci_job_id, ci_job_request, CiProfile};
use crate::forgejo_registration::Registration;
use crate::forgejo_registration_tests::{connections, runner_json, TOKEN};
use crate::{Coordinator, SqliteStore};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wrq_core::{ForgejoScope, HostConfig, JobId};
use wrq_runner::Phase;

const HOST: &str =
    "[cpus]\ngeneral = [0,1,2,3]\ntla = []\n[memory]\ntotal = \"20GiB\"\nreserve = \"1GiB\"\n";

pub(crate) fn host(api_url: &str, token_file: &str, config_dir: &str) -> HostConfig {
    HostConfig::parse(&format!(
        "{HOST}[forges.forgejo]\nkind = 'forgejo'\napi_url = {api_url:?}\nrepositories = [\"owner/repo\"]\n\
         token_file = {token_file:?}\nconfig_dir = {config_dir:?}\nimage = \"runner:1\"\n\
         registration_file = {token_file:?}\npoll_interval_secs = 1\n"
    ))
    .unwrap()
}

fn open(root: &Path, config: HostConfig) -> Coordinator<SqliteStore> {
    Coordinator::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        config,
        120_000,
    )
    .unwrap()
}

pub(crate) fn waiting(handles: &[&str]) -> Vec<(String, WaitingJob)> {
    handles
        .iter()
        .map(|handle| {
            (
                "owner/repo".to_owned(),
                WaitingJob {
                    handle: (*handle).to_owned(),
                    labels: vec![],
                    repo_id: 0,
                    run_id: 0,
                    name: String::new(),
                    head_sha: None,
                    metadata: None,
                },
            )
        })
        .collect()
}

fn root() -> tempfile::TempDir {
    tempfile::tempdir_in("../../tmp").unwrap()
}

#[test]
fn image_fence_defers_forgejo_handle_without_marking_it_seen() {
    let dir = root();
    let engine = root();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", engine.path());
    std::fs::write(engine.path().join("batch-prune"), r#"{"state":"ambiguous","versions":["localhost/tool:old"],"epoch":1,"owner":"test","at_ms":0}"#).unwrap();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    coordinator.local_host = Some("local".into());
    let handles = waiting(&["h"]);
    let problem = coordinator
        .place_ci_jobs(&handles, 1, FORGET_AFTER_MS)
        .unwrap()
        .unwrap();
    assert!(problem.to_string().contains("image prune fence"));
    assert!(!coordinator.state.ci_handles.contains_key("h"));
    assert!(!coordinator.state.jobs.contains_key(&ci_job_id("h")));
    let mut clear = crate::Request::new("images-base-clear");
    clear.host = Some("local".into());
    clear.id = Some("prune".into());
    assert!(crate::base_prune_tests::ask(&mut coordinator, &clear)
        .join()
        .unwrap()
        .image_plan
        .is_some());
    assert!(coordinator
        .place_ci_jobs(&handles, 2, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    assert!(coordinator.state.ci_handles.contains_key("h"));
    assert_eq!(coordinator.state.jobs[&ci_job_id("h")].phase, Phase::Queued);
}

#[test]
fn a_poll_over_unchanged_handles_makes_zero_saves() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    coordinator.place_ci_jobs(&[], 1, FORGET_AFTER_MS).unwrap();
    assert_eq!(
        coordinator.store.line(None),
        "saves=0 bytes=na state_json_bytes=0 by=none"
    );
    coordinator
        .place_ci_jobs(&waiting(&["h", "h2", "h3"]), 1, FORGET_AFTER_MS)
        .unwrap();
    coordinator.store.line(None);
    coordinator
        .place_ci_jobs(&waiting(&["h", "h2", "h3"]), 2, FORGET_AFTER_MS)
        .unwrap();
    assert_eq!(
        coordinator.store.line(None),
        "saves=0 bytes=na state_json_bytes=0 by=none"
    );
}

#[test]
fn a_poll_that_changes_two_handles_makes_one_save() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    coordinator
        .place_ci_jobs(&waiting(&["h", "h2"]), 1, FORGET_AFTER_MS)
        .unwrap();
    assert!(coordinator.store.line(None).contains("saves=1 "));
}

#[test]
fn an_unchanged_poll_refreshes_last_seen_in_memory_without_a_save() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    coordinator
        .place_ci_jobs(&waiting(&["h"]), 1, FORGET_AFTER_MS)
        .unwrap();
    coordinator.store.line(None);
    coordinator
        .place_ci_jobs(&waiting(&["h"]), 100, FORGET_AFTER_MS)
        .unwrap();
    assert_eq!(coordinator.state.ci_handles["h"].last_seen_ms, 100);
    assert!(coordinator.store.line(None).contains("saves=0 "));
    coordinator
        .place_ci_jobs(&[], FORGET_AFTER_MS + 1, FORGET_AFTER_MS)
        .unwrap();
    assert!(coordinator.state.ci_handles.contains_key("h"));
}

#[test]
fn a_restart_gives_recorded_handles_a_fresh_grace_window() {
    let dir = root();
    let config = host("http://unused", "/t", "/cfg");
    let mut coordinator = open(dir.path(), config.clone());
    coordinator
        .place_ci_jobs(&waiting(&["h"]), 1, FORGET_AFTER_MS)
        .unwrap();
    drop(coordinator);
    let before = crate::service::now();
    let mut coordinator = open(dir.path(), config);
    let last_seen = coordinator.state.ci_handles["h"].last_seen_ms;
    assert!(last_seen >= before);
    coordinator
        .place_ci_jobs(&[], last_seen + FORGET_AFTER_MS - 1, FORGET_AFTER_MS)
        .unwrap();
    assert!(coordinator.state.ci_handles.contains_key("h"));
    coordinator
        .place_ci_jobs(&[], last_seen + FORGET_AFTER_MS, FORGET_AFTER_MS)
        .unwrap();
    assert!(!coordinator.state.ci_handles.contains_key("h"));
}

#[test]
fn failed_forgejo_save_stays_pending_for_retry() {
    use crate::Store;
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON state BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .unwrap();
    coordinator
        .place_ci_jobs(&waiting(&["h"]), 1, FORGET_AFTER_MS)
        .unwrap_err();
    db.execute_batch("DROP TRIGGER refuse").unwrap();
    coordinator.save_when_due(false, 2).unwrap();
    assert!(coordinator
        .store
        .load()
        .unwrap()
        .unwrap()
        .ci_handles
        .contains_key("h"));
}

#[test]
fn poll_labels_set_job_resources_and_unsupported_jobs_wait() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let mut jobs = waiting(&["sized", "unsupported"]);
    jobs[0].1.labels = vec!["cpu-2".into(), "mem-4".into()];
    jobs[1].1.labels = vec!["cpu-3".into()];
    let problem = coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap()
        .unwrap();
    assert!(problem
        .to_string()
        .contains("unsupported size label: cpu-3"));
    let request = coordinator.state.jobs[&ci_job_id("sized")]
        .ci
        .as_ref()
        .unwrap();
    assert_eq!((request.cpus, request.memory_mib), (2, 4096));
    assert!(!coordinator.state.ci_handles.contains_key("unsupported"));
}

#[test]
fn one_job_log_finds_real_logrus_message_after_preamble_but_not_after_bound() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let mut jobs = waiting(&["real", "late"]);
    for (_, job) in &mut jobs {
        job.repo_id = 2;
    }
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let preamble = [
        r#"time="2026-11-23T13:02:29Z" level=warning msg="Missing env file""#,
        r#"time="2026-11-23T13:02:29Z" level=info msg="Starting job""#,
        r#"time="2026-11-23T13:02:29Z" level=info msg="runner: wrq""#,
        r#"time="2026-11-23T13:02:29Z" level=info msg="single task poller launched""#,
        r#"time="2026-11-23T13:02:29Z" level=info msg="single task poller successfully fetched one task""#,
        r#"time="2026-11-23T13:02:29Z" level=info msg="task 4677 repo is sergey/ruex https://data.forgejo.org https://git.pve.local""#,
    ];
    let attempt = |lines: Vec<&str>| {
        let mut value = serde_json::to_value(crate::pool_service_tests::ended_attempt()).unwrap();
        value["log"] = lines.iter().enumerate().map(|(i, text)| serde_json::json!({ "sequence": i + 1, "newline": true, "timestamp_ms": 0, "service": "job", "stream": "Stdout", "text": text })).collect();
        serde_json::from_value(value).unwrap()
    };
    let real = coordinator.state.jobs.get_mut(&ci_job_id("real")).unwrap();
    crate::forgejo_ci::observe_log_project(real, &attempt(preamble[..5].to_vec()));
    assert_eq!(real.forgejo.as_ref().unwrap().project, "repo-2");
    crate::forgejo_ci::observe_log_project(real, &attempt(preamble.to_vec()));
    assert_eq!(real.forgejo.as_ref().unwrap().project, "sergey/ruex");
    let late = coordinator.state.jobs.get_mut(&ci_job_id("late")).unwrap();
    let mut lines = vec!["unrelated output"; 64];
    crate::forgejo_ci::observe_log_project(late, &attempt(lines.clone()));
    assert!(late.forgejo_log_checked);
    lines.push("task 7 repo is wrong/repository");
    crate::forgejo_ci::observe_log_project(late, &attempt(lines.clone()));
    assert_eq!(late.forgejo.as_ref().unwrap().project, "repo-2");
    late.forgejo_log_checked = false;
    crate::forgejo_ci::observe_log_project(late, &attempt(lines));
    assert!(late.forgejo_log_checked);
    assert_eq!(late.forgejo.as_ref().unwrap().project, "repo-2");
}

#[test]
fn one_job_log_supplies_project_only_until_lookup_resolves() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let mut jobs = waiting(&["log", "bad", "resolved"]);
    for (_, job) in &mut jobs {
        job.repo_id = 2;
    }
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let observe = |coordinator: &mut Coordinator<SqliteStore>, handle: &str, line: &str| {
        let mut value = serde_json::to_value(crate::pool_service_tests::ended_attempt()).unwrap();
        value["phase"] = serde_json::json!("Running");
        value["log"] = serde_json::json!([{ "sequence": 1, "newline": true, "timestamp_ms": 0, "service": "job", "stream": "Stdout", "text": line }]);
        coordinator
            .observed(
                &ci_job_id(handle),
                Ok(serde_json::from_value(value).unwrap()),
                false,
            )
            .unwrap();
    };
    let project = |coordinator: &Coordinator<SqliteStore>, handle: &str| {
        coordinator.state.jobs[&ci_job_id(handle)]
            .forgejo
            .as_ref()
            .unwrap()
            .project
            .clone()
    };
    assert_eq!(project(&coordinator, "log"), "repo-2");
    observe(&mut coordinator, "log", "task 7 repo is sergey/ruex");
    assert_eq!(project(&coordinator, "log"), "sergey/ruex");
    let saved = &coordinator.state.jobs[&ci_job_id("log")];
    let serialized = serde_json::to_value(saved).unwrap();
    assert_eq!(serialized["forgejo_log_checked"], true);
    let restored: crate::Job = serde_json::from_value(serialized).unwrap();
    assert!(restored.forgejo_log_checked);
    assert!(serde_json::to_value(restored.public())
        .unwrap()
        .get("forgejo_log_checked")
        .is_none());
    observe(&mut coordinator, "bad", "task 7 repo is ../unsafe");
    assert_eq!(project(&coordinator, "bad"), "repo-2");
    observe(&mut coordinator, "bad", "task 7 repo is owner/repo");
    assert_eq!(project(&coordinator, "bad"), "owner/repo");
    let source = coordinator
        .state
        .jobs
        .get_mut(&ci_job_id("log"))
        .unwrap()
        .forgejo
        .as_mut()
        .unwrap();
    source.project = "owner/lookup".into();
    source.resolved_repository = true;
    observe(&mut coordinator, "log", "task 7 repo is sergey/ruex");
    assert_eq!(project(&coordinator, "log"), "owner/lookup");
    let source = coordinator
        .state
        .jobs
        .get_mut(&ci_job_id("resolved"))
        .unwrap()
        .forgejo
        .as_mut()
        .unwrap();
    source.project = "owner/authoritative".into();
    source.resolved_repository = true;
    observe(
        &mut coordinator,
        "resolved",
        "task 7 repo is another/repository",
    );
    assert_eq!(project(&coordinator, "resolved"), "owner/authoritative");
}

#[test]
fn one_job_log_rejects_invalid_names_and_incomplete_records() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let mut jobs = waiting(&["parse"]);
    jobs[0].1.repo_id = 2;
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let id = ci_job_id("parse");
    let mut value = serde_json::to_value(crate::pool_service_tests::ended_attempt()).unwrap();
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    crate::forgejo_ci::observe_log_project(job, &serde_json::from_value(value.clone()).unwrap());
    assert!(!job.forgejo_log_checked);
    value["log"] = serde_json::json!([{ "sequence": 1, "newline": false, "timestamp_ms": 0, "service": "job", "stream": "Stdout", "text": "task 7 repo is owner/name" }]);
    crate::forgejo_ci::observe_log_project(job, &serde_json::from_value(value.clone()).unwrap());
    assert!(!job.forgejo_log_checked);
    value["log"][0]["newline"] = serde_json::json!(true);
    value["log"][0]["stream"] = serde_json::json!("Marker");
    crate::forgejo_ci::observe_log_project(job, &serde_json::from_value(value.clone()).unwrap());
    assert!(!job.forgejo_log_checked);
    value["log"][0]["stream"] = serde_json::json!("Stdout");
    value["log"][0]["service"] = serde_json::json!("sidecar");
    crate::forgejo_ci::observe_log_project(job, &serde_json::from_value(value).unwrap());
    assert!(!job.forgejo_log_checked);
    for line in [
        "other 7 repo is owner/name",
        "task x repo is owner/name",
        "task 7 wrong is owner/name",
        "task 7 repo was owner/name",
        "task 7 repo is",
        "task 7 repo is owner",
        "task 7 repo is /name",
        "task 7 repo is owner/..",
        "task 7 repo is owner/a/b",
        "task 7 repo is owner/é",
        &format!("task 7 repo is owner/{}", "x".repeat(256)),
    ] {
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.forgejo_log_checked = false;
        let mut value = serde_json::to_value(crate::pool_service_tests::ended_attempt()).unwrap();
        value["log"] = serde_json::json!([{ "sequence": 1, "newline": true, "timestamp_ms": 0, "service": "job", "stream": "Stdout", "text": line }]);
        crate::forgejo_ci::observe_log_project(job, &serde_json::from_value(value).unwrap());
        assert_eq!(job.forgejo.as_ref().unwrap().project, "repo-2", "{line}");
        assert!(!job.forgejo_log_checked);
    }
}

#[test]
fn metadata_failure_keeps_the_job_and_retries() {
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (path, status, body) in [
            ("/repositories/42", "404 Not Found", "{}"),
            (
                "/repositories/42",
                "200 OK",
                r#"{"id":42,"full_name":"sergey/ruex"}"#,
            ),
            (
                "/repos/sergey/ruex/actions/runs/99",
                "200 OK",
                r#"{"id":99,"repository":{"id":42},"trigger_user":{"id":3,"login":"pusher"},"event":"push","head_commit":{"author":{"login":"commit-author"}},"workflow_id":"checks.yml","commit_sha":"3a4b5c6d01234567","index_in_repo":2739,"prettyref":"main","title":"change","html_url":"https://git.pve.local/sergey/ruex/actions/runs/2739"}"#,
            ),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 2048];
            let count = stream.read(&mut request).unwrap();
            assert!(String::from_utf8_lossy(&request[..count]).starts_with(&format!("GET {path} ")));
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let config = host(&url, &token_file(dir.path()), "/cfg");
    let mut coordinator = open(dir.path(), config.clone());
    let mut jobs = waiting(&["h"]);
    jobs[0].1.repo_id = 42;
    jobs[0].1.run_id = 99;
    jobs[0].1.name = "gate".into();
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let job = &coordinator.state.jobs[&ci_job_id("h")];
    let source = job.forgejo.clone().unwrap();
    assert_eq!(source.project, "repo-42");
    let source = crate::forgejo_ci::resolve(config.only_forgejo().unwrap(), source);
    assert!(!source.resolved_repository);
    let source = crate::forgejo_ci::resolve(config.only_forgejo().unwrap(), source);
    let json = serde_json::to_value(&source).unwrap();
    assert_eq!(json["actor"], "pusher");
    assert_eq!(json["event"], "push");
    assert_eq!(source.project, "sergey/ruex");
    assert_eq!(source.commit.as_deref(), Some("3a4b5c6d"));
    assert_eq!(source.run, Some(2739));
    assert_eq!(source.r#ref.as_deref(), Some("main"));
    assert!(source.run_url.unwrap().ends_with("/runs/2739"));
    assert_eq!(source.title.as_deref(), Some("change"));
    assert_eq!(source.workflow_id.as_deref(), Some("checks.yml"));
    server.join().unwrap();
}

#[test]
fn run_trigger_requires_matching_run_and_a_real_user() {
    use serde_json::json;
    for (run_id, repo_id, event, schedule, user, expected_event) in [
        (
            99,
            2,
            "schedule",
            0,
            json!({"id":3,"login":"owner"}),
            Some("schedule"),
        ),
        (
            99,
            2,
            "push",
            1,
            json!({"id":3,"login":"owner"}),
            Some("schedule"),
        ),
        (
            99,
            2,
            "workflow_dispatch",
            0,
            json!(null),
            Some("workflow_dispatch"),
        ),
        (
            99,
            2,
            "push",
            0,
            json!({"id":-1,"login":"ghost"}),
            Some("push"),
        ),
        (99, 2, "push", 0, json!({"id":3,"login":""}), Some("push")),
        (
            99,
            2,
            "push",
            0,
            json!({"id":3,"login":"bad\nlogin"}),
            Some("push"),
        ),
        (99, 2, "", 0, json!({"id":3,"login":"owner"}), None),
        (
            99,
            2,
            "bad\nevent",
            0,
            json!({"id":3,"login":"owner"}),
            None,
        ),
        (100, 2, "push", 0, json!({"id":3,"login":"owner"}), None),
        (99, 3, "push", 0, json!({"id":3,"login":"owner"}), None),
    ] {
        let mut source = crate::http_tests::forgejo_source();
        assert_eq!((source.run_id, source.repo_id), (99, 2));
        crate::forgejo_ci::record_run_trigger(
            &mut source,
            &json!({
                "id": run_id, "repository": {"id":repo_id}, "event":event,
                "ScheduleID": schedule, "trigger_user": user,
                "trigger_event": if schedule > 0 { "schedule" } else { "" },
                "event_payload": {"sender":{"id":3,"login":"owner"}},
            }),
        );
        assert_eq!(source.event.as_deref(), expected_event);
        assert_eq!(source.actor, None);
    }
}

#[test]
fn waiting_ci_uses_enriched_workflow_then_freezes_it_at_admission() {
    use crate::run_figures::{FiguresKey, RunFigures};
    use crate::sample_store::SampleStore;
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for body in [
            r#"{"id":42,"full_name":"owner/repo"}"#,
            r#"{"workflow_id":"checks.yml"}"#,
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 2048];
            assert!(stream.read(&mut request).unwrap() > 0);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let mut config = HostConfig::parse("[cpus]\ngeneral=[0,1,2,3]\ntla=[]\n[memory]\ntotal='20GiB'\nreserve='1GiB'\n[admit_by_history]\ncpu=true\n").unwrap();
    config.forges = host(&url, &token_file(dir.path()), "/cfg").forges;
    let mut coordinator = open(dir.path(), config.clone());
    let mut jobs = waiting(&["h", "h2"]);
    for (_, job) in &mut jobs {
        job.repo_id = 42;
        job.run_id = 99;
        job.name = "gate".into();
    }
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let id = ci_job_id("h");
    let source = coordinator.state.jobs[&id].forgejo.clone().unwrap();
    assert!(coordinator.state.jobs[&id].figures_key().is_none());
    let source = crate::forgejo_ci::resolve(config.only_forgejo().unwrap(), source);
    server.join().unwrap();
    for handle in ["h", "h2"] {
        coordinator
            .state
            .jobs
            .get_mut(&ci_job_id(handle))
            .unwrap()
            .forgejo = Some(source.clone());
    }
    let key = FiguresKey::Ci {
        repo_id: 42,
        workflow: "checks.yml".into(),
        job: "gate".into(),
    };
    let figures = RunFigures {
        cpu_mean: 0.2,
        cpu_median: 0.2,
        cpu_p90: 0.2,
        cpu_peak: 0.2,
        memory_peak: 0,
        throttled_usec: 0,
        contended_share: None,
        frozen_usec: 0,
        memory_summed: false,
    };
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        for n in 0..3 {
            store
                .save_figures(&format!("ci-old-{n}"), 0, Some(&key), "passed", n, &figures)
                .unwrap();
        }
    }
    crate::admission_cpu::refresh_running(&mut coordinator, 100_000);
    let admission = coordinator.state.ledger.admit_next().unwrap();
    let job = coordinator
        .state
        .jobs
        .get_mut(&admission.id.to_string())
        .unwrap();
    job.record_admission(&admission, None, None);
    job.forgejo.as_mut().unwrap().workflow_id = Some("later.yml".into());
    assert_eq!(job.figures_key(), Some(key));
    assert!(
        coordinator.state.ledger.admit_next().is_some(),
        "both measured CI jobs fit"
    );
}

#[test]
fn repository_scope_refusal_is_logged_once_and_visible_in_status() {
    for missing in [true, false] {
        let dir = root();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 2048];
                assert!(stream.read(&mut request).unwrap() > 0);
                let (status, body) = if missing {
                    (
                        "403 Forbidden",
                        r#"{"message":"token does not have at least one of required scope(s): [read:repository]"}"#,
                    )
                } else {
                    ("200 OK", r#"{"id":42,"full_name":"owner/repo"}"#)
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let config = host(&url, &token_file(dir.path()), "/cfg");
        let mut coordinator = open(dir.path(), config.clone());
        let mut jobs = waiting(&["a", "b", "c"]);
        for job in &mut jobs {
            job.1.repo_id = 42;
        }
        coordinator
            .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
            .unwrap();
        let mut poller = CiPoller::default();
        let mut lines = Vec::new();
        for (i, (_, job)) in jobs.iter().enumerate() {
            let source = coordinator.state.jobs[&ci_job_id(&job.handle)]
                .forgejo
                .clone()
                .unwrap();
            let (source, result) =
                crate::forgejo_ci::resolve_observed(config.only_forgejo().unwrap(), source);
            if missing {
                assert_eq!(source.project, "repo-42");
            }
            if let Some(line) = poller.record_repository_result(&mut coordinator, result) {
                lines.push(line);
            }
            let status = coordinator
                .handle(&crate::Request::new("status"), i as u64)
                .unwrap();
            let expected = if missing {
                "HTTP 403: token lacks read:repository: CI project names rely on one-job logs"
            } else {
                "ok"
            };
            assert_eq!(status.forgejo_status.as_deref(), Some(expected));
            let wire = serde_json::to_value(&status).unwrap();
            let generated: wrq_api::types::ClientStatus = serde_json::from_value(wire).unwrap();
            assert_eq!(generated.forgejo_status.as_deref(), Some(expected));
        }
        assert_eq!(lines.len(), usize::from(missing));
        if missing {
            assert!(lines[0].contains("HTTP 403") && lines[0].contains("read:repository"));
        }
        server.join().unwrap();
    }
}

#[test]
fn poller_publishes_observed_scope_refusal() {
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 2048];
        assert!(stream.read(&mut request).unwrap() > 0);
        let body = r#"{"message":"token does not have at least one of required scope(s): [read:repository]"}"#;
        write!(
            stream,
            "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let mut coordinator = open(dir.path(), host(&url, &token_file(dir.path()), "/cfg"));
    let mut jobs = waiting(&["one"]);
    jobs[0].1.repo_id = 42;
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let mut poller = CiPoller::default();
    poller.resolve_step(&mut coordinator, 1);
    let start = Instant::now();
    while !poller.resolution_finished() {
        assert!(start.elapsed() < Duration::from_secs(4));
        std::thread::yield_now();
    }
    poller.resolve_step(&mut coordinator, 1);
    assert_eq!(
        coordinator
            .handle(&crate::Request::new("status"), 1)
            .unwrap()
            .forgejo_status
            .as_deref(),
        Some("HTTP 403: token lacks read:repository: CI project names rely on one-job logs")
    );
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("one")]
            .forgejo
            .as_ref()
            .unwrap()
            .project,
        "repo-42"
    );
    server.join().unwrap();
}

#[test]
fn resolved_metadata_survives_failed_save_then_runner_stop() {
    use crate::Store;
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 2048];
        assert!(stream.read(&mut request).unwrap() > 0);
        let body = r#"{"id":42,"full_name":"sergey/ruex"}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let mut coordinator = open(dir.path(), host(&url, &token_file(dir.path()), "/cfg"));
    let mut jobs = waiting(&["h"]);
    jobs[0].1.repo_id = 42;
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON state BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .unwrap();
    let mut poller = CiPoller::default();
    poller.resolve_step(&mut coordinator, 1);
    let start = Instant::now();
    while !poller.resolution_finished() {
        assert!(start.elapsed() < Duration::from_secs(4));
        std::thread::yield_now();
    }
    poller.resolve_step(&mut coordinator, 1);
    server.join().unwrap();
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("h")]
            .forgejo
            .as_ref()
            .unwrap()
            .project,
        "sergey/ruex"
    );
    db.execute_batch("DROP TRIGGER refuse").unwrap();
    crate::drain::drain(
        &mut coordinator,
        std::collections::BTreeMap::new(),
        Duration::ZERO,
        |_| Ok(()),
        |_, _, _| Ok(()),
    )
    .unwrap();
    let saved = coordinator.store.load().unwrap().unwrap();
    assert_eq!(
        saved.jobs[&ci_job_id("h")]
            .forgejo
            .as_ref()
            .unwrap()
            .project,
        "sergey/ruex"
    );
}

#[test]
fn forge_branch_requires_a_matching_push_with_a_full_branch_ref() {
    for (event, payload, pretty, expected) in [
        ("push", r#"{"ref":"refs/heads/main"}"#, "main", Some("main")),
        ("push", r#"{"ref":"refs/tags/main"}"#, "main", None),
        ("push", r#"{"ref":"refs/heads/other"}"#, "main", None),
        ("push", r#"{"ref":"refs/heads/"}"#, "", None),
        ("push", "invalid", "main", None),
        ("pull_request", r#"{"ref":"refs/heads/main"}"#, "main", None),
    ] {
        let mut source = crate::http_tests::forgejo_source();
        crate::forgejo_ci::record_run_trigger(
            &mut source,
            &serde_json::json!({
                "id": 99, "repository": {"id": 2}, "event": event,
                "prettyref": pretty, "event_payload": payload
            }),
        );
        assert!(source.branch_checked, "{event} {payload}");
        assert_eq!(source.branch.as_deref(), expected, "{event} {payload}");
    }
}

#[test]
fn queued_legacy_forge_run_verifies_its_branch_after_restart() {
    use crate::Store as _;
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    pool.hosts
        .get_mut("0")
        .unwrap()
        .ledger
        .reload(host(&url, &token_file(dir.path()), "/cfg"));
    let mut coordinator = open_pool(dir.path(), pool.clone());
    coordinator
        .place_ci_jobs(&waiting(&["legacy"]), 1, FORGET_AFTER_MS)
        .unwrap();
    let id = ci_job_id("legacy");
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.forgejo = Some(crate::http_tests::forgejo_source());
    // Previous builds saved the run and display ref, but not a verified branch.
    job.forgejo_trigger_pending = false;
    coordinator.store.save(&coordinator.state).unwrap();
    drop(coordinator);

    pool.hosts.get_mut("0").unwrap().accept = Some(wrq_core::PoolAccept {
        branches: Some(vec!["main".into()]),
        ..Default::default()
    });
    let mut coordinator = open_pool(dir.path(), pool);
    let waiting = coordinator.state.pool.as_ref().unwrap();
    assert_eq!(
        waiting.waiting_reason("0", &JobId::new(&id)).as_deref(),
        Some("not accepted by accept.branches")
    );
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 2048];
        let size = stream.read(&mut request).unwrap();
        assert!(String::from_utf8_lossy(&request[..size])
            .starts_with("GET /repos/sergey/ruex/actions/runs/99 "));
        let body = r#"{"id":99,"repository":{"id":2},"event":"push","prettyref":"main","event_payload":"{\"ref\":\"refs/heads/main\"}"}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let mut poller = CiPoller::default();
    poller.resolve_step(&mut coordinator, 2);
    let start = Instant::now();
    while !poller.resolution_finished() {
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "legacy run lookup did not finish"
        );
        std::thread::yield_now();
    }
    poller.resolve_step(&mut coordinator, 2);
    server.join().unwrap();
    let saved = coordinator.store.load().unwrap().unwrap();
    let source = saved.jobs[&id].forgejo.as_ref().unwrap();
    assert_eq!(source.run, Some(2739));
    assert!(source.branch_checked);
    assert_eq!(source.branch.as_deref(), Some("main"));
    let mut pool = saved.pool.unwrap();
    assert_eq!(
        pool.admit_next(|_| true).unwrap().admission.id,
        JobId::new(id)
    );
}

#[test]
fn poller_retries_and_reuses_resolved_metadata() {
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (status, body) in [
            ("404 Not Found", "{}"),
            ("200 OK", r#"{"id":42,"full_name":"sergey/ruex"}"#),
            (
                "200 OK",
                r#"{"id":99,"repository":{"id":42},"trigger_user":{"id":3,"login":"pusher"},"event":"push","event_payload":"{\"ref\":\"refs/heads/main\"}","commit_sha":"3a4b5c6d01234567","index_in_repo":2739,"prettyref":"main","title":"change","html_url":"https://git.pve.local/sergey/ruex/actions/runs/2739"}"#,
            ),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 2048];
            assert!(stream.read(&mut request).unwrap() > 0);
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let config = host(&url, &token_file(dir.path()), "/cfg");
    let pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    let mut value = serde_json::to_value(pool).unwrap();
    value["hosts"]["0"]["accept"] = serde_json::json!({
        "repositories": ["sergey/ruex"], "actors": ["pusher"], "branches": ["main"],
        "jobs": ["gate"], "events": ["push"]
    });
    let mut pool: wrq_core::Pool = serde_json::from_value(value).unwrap();
    pool.hosts.get_mut("0").unwrap().ledger.reload(config);
    let mut coordinator = open_pool(dir.path(), pool);
    let mut jobs = waiting(&["h"]);
    jobs[0].1.repo_id = 42;
    jobs[0].1.run_id = 99;
    jobs[0].1.name = "gate".into();
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let saved = serde_json::to_value(coordinator.state.pool.as_ref().unwrap()).unwrap();
    let queued_source = &saved["waiting"][0]["source"];
    assert_eq!(queued_source["project"], "owner/repo");
    assert_eq!(queued_source["forge"]["forge"], "forgejo");
    assert_eq!(queued_source["forge"]["repository"], "owner/repo");
    assert!(queued_source["forge"]["actor"].is_null());
    assert!(coordinator
        .state
        .pool
        .clone()
        .unwrap()
        .admit_next(|_| true)
        .is_none());
    let mut poller = CiPoller::default();
    let wait = |poller: &CiPoller| {
        let start = Instant::now();
        while !poller.resolution_finished() {
            assert!(start.elapsed() < Duration::from_secs(4));
            std::thread::yield_now();
        }
    };
    poller.resolve_step(&mut coordinator, 1);
    wait(&poller);
    poller.resolve_step(&mut coordinator, 1);
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("h")]
            .forgejo
            .as_ref()
            .unwrap()
            .project,
        "repo-42"
    );
    poller.resolve_step(&mut coordinator, 1001);
    wait(&poller);
    coordinator
        .state
        .jobs
        .get_mut(&ci_job_id("h"))
        .unwrap()
        .fault = Some("pending".into());
    coordinator.unsaved = true;
    poller.resolve_step(&mut coordinator, 1001);
    assert!(!coordinator.unsaved);
    assert_eq!(saved_fault(&coordinator).as_deref(), Some("pending"));
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("h")]
            .forgejo
            .as_ref()
            .unwrap()
            .run,
        Some(2739)
    );
    let source = coordinator.state.jobs[&ci_job_id("h")]
        .forgejo
        .as_ref()
        .unwrap();
    assert_eq!(source.actor.as_deref(), Some("pusher"));
    assert_eq!(source.event.as_deref(), Some("push"));
    let saved = crate::Store::load(&coordinator.store).unwrap().unwrap();
    let pool = serde_json::to_value(saved.pool.unwrap()).unwrap();
    let forge = &pool["waiting"][0]["source"]["forge"];
    assert_eq!(forge["repository"], "sergey/ruex");
    assert_eq!(forge["actor"], "pusher");
    assert_eq!(forge["event"], "push");
    assert_eq!(forge["ref"], "main");
    let mut eligible = coordinator.state.pool.clone().unwrap();
    assert_eq!(
        eligible.admit_next(|_| true).unwrap().admission.id,
        JobId::new(ci_job_id("h"))
    );
    server.join().unwrap();
    jobs[0].1.handle = "h2".into();
    coordinator
        .place_ci_jobs(&jobs, 2, FORGET_AFTER_MS)
        .unwrap();
    // This handle settles before its first metadata turn, after the run was cached.
    coordinator
        .state
        .jobs
        .get_mut(&ci_job_id("h2"))
        .unwrap()
        .phase = Phase::Ended;
    poller.resolve_step(&mut coordinator, 2001);
    wait(&poller);
    poller.resolve_step(&mut coordinator, 2001);
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("h2")]
            .forgejo
            .as_ref()
            .unwrap()
            .run,
        Some(2739)
    );
    let job = &coordinator.state.jobs[&ci_job_id("h2")];
    let saved = crate::Store::load(&coordinator.store).unwrap().unwrap();
    let source = saved.jobs[&job.id].forgejo.as_ref().unwrap();
    assert_eq!(source.actor.as_deref(), Some("pusher"));
    assert_eq!(source.event.as_deref(), Some("push"));
    let base = job
        .ci
        .as_ref()
        .unwrap()
        .config("0", "net", ("ci-j", "r1", "host"), None)
        .unwrap();
    let config = crate::forgejo_job::with_source_labels(
        &base,
        job.forgejo
            .as_ref()
            .map(|source| (source, job.name.as_str())),
    )
    .unwrap();
    assert!(config.contains("wrq.source.project=sergey/ruex"));
    assert!(config.contains("wrq.source.commit=3a4b5c6d"));
    assert!(config.contains("wrq.source.run=2739"));
    assert!(config.contains("wrq.name=gate"));
    poller.finish();
}

fn saved_fault(coordinator: &Coordinator<SqliteStore>) -> Option<String> {
    crate::Store::load(&coordinator.store)
        .unwrap()
        .unwrap()
        .jobs[&ci_job_id("h")]
        .fault
        .clone()
}

#[test]
fn pending_lookup_does_not_delay_one_job_config() {
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut bytes = [0; 2048];
        assert!(stream.read(&mut bytes).unwrap() > 0);
        ready_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(4)).unwrap();
        write!(
            stream,
            "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        )
        .unwrap();
    });
    let registration = dir.path().join("registration");
    private_file(&registration, 0o600, &runner_json());
    let mut config = host(
        &url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    config.forgejo_mut("forgejo").unwrap().registration_file =
        registration.to_string_lossy().into_owned();
    let mut coordinator = open(dir.path(), config);
    let mut jobs = waiting(&["pending"]);
    jobs[0].1.repo_id = 42;
    jobs[0].1.name = "gate".into();
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let mut poller = CiPoller::default();
    poller.resolve_step(&mut coordinator, 1);
    ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let job = &coordinator.state.jobs[&ci_job_id("pending")];
    let request = job.ci.as_ref().unwrap();
    let registration = Registration::read(&request.registration_file).unwrap();
    crate::forgejo_ci::prepare_with_source(
        request,
        &registration,
        &[0],
        "net",
        ("ci-j", "r1", "host"),
        job.forgejo
            .as_ref()
            .map(|source| (source, job.name.as_str())),
        None,
    )
    .unwrap();
    let config = std::fs::read_to_string(&request.config_file).unwrap();
    assert!(config.contains("wrq.source.project=repo-42"));
    assert!(config.contains("wrq.source.repo_id=42"));
    assert!(config.contains("wrq.name=gate"));
    let mut known = request.clone();
    known.workflow_id = Some("checks.yml".into());
    crate::forgejo_ci::prepare_with_source(
        &known,
        &registration,
        &[0],
        "net",
        ("ci-j", "r1", "host"),
        job.forgejo
            .as_ref()
            .map(|source| (source, job.name.as_str())),
        None,
    )
    .unwrap();
    assert!(std::fs::read_to_string(&known.config_file)
        .unwrap()
        .contains("wrq.source.workflow=checks.yml"));
    release_tx.send(()).unwrap();
    server.join().unwrap();
    poller.finish();
}

#[test]
fn resolver_skips_ended_jobs_with_missing_metadata() {
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let config = host(&url, &token_file(dir.path()), "/cfg");
    let mut coordinator = open(dir.path(), config);
    let mut jobs = waiting(&["ended"]);
    jobs[0].1.repo_id = 42;
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    coordinator
        .state
        .jobs
        .get_mut(&ci_job_id("ended"))
        .unwrap()
        .phase = Phase::Ended;
    let mut poller = CiPoller::default();
    poller.resolve_step(&mut coordinator, 1);
    poller.finish();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn an_uncached_ended_run_gets_one_final_metadata_attempt() {
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (path, status, body) in [
            (
                "/repositories/42",
                "200 OK",
                r#"{"id":42,"full_name":"owner/repo"}"#,
            ),
            ("/repos/owner/repo/actions/runs/99", "404 Not Found", "{}"),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 2048];
            let count = stream.read(&mut request).unwrap();
            assert!(String::from_utf8_lossy(&request[..count]).starts_with(&format!("GET {path} ")));
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let mut coordinator = open(dir.path(), host(&url, &token_file(dir.path()), "/cfg"));
    let mut jobs = waiting(&["short"]);
    jobs[0].1.repo_id = 42;
    jobs[0].1.run_id = 99;
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let id = ci_job_id("short");
    let saved = crate::Store::load(&coordinator.store).unwrap().unwrap();
    assert!(saved.jobs[&id].forgejo_trigger_pending);
    coordinator.state.jobs.get_mut(&id).unwrap().phase = Phase::Ended;
    let mut poller = CiPoller::default();
    poller.resolve_step(&mut coordinator, 1);
    let deadline = Instant::now() + Duration::from_secs(4);
    while !poller.resolution_finished() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    poller.resolve_step(&mut coordinator, 1);
    server.join().unwrap();
    let saved = crate::Store::load(&coordinator.store).unwrap().unwrap();
    let job = &saved.jobs[&id];
    assert_eq!(job.phase, Phase::Ended);
    assert!(!job.forgejo_trigger_pending);
    assert_eq!(job.forgejo.as_ref().unwrap().actor, None);
}

#[test]
fn workflow_job_name_is_used_for_the_placed_job() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let mut jobs = waiting(&["h"]);
    jobs[0].1.name = "gate with spaces".into();
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let job = &coordinator.state.jobs[&ci_job_id("h")];
    assert_eq!(job.name, "gate with spaces");
    assert!(wrq_core::JobFile::parse(&job.job_file)
        .unwrap()
        .job(&job.name)
        .is_ok());
}

#[test]
fn workflow_label_marks_ci_freeze_ready_even_with_the_same_job_name() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let mut jobs = waiting(&["marked", "ordinary"]);
    jobs[0].1.name = "gate".into();
    jobs[1].1.name = "gate".into();
    jobs[0].1.labels.push("freeze-ready".into());
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let saved = crate::Store::load(&coordinator.store).unwrap().unwrap();
    for (handle, expected) in [("marked", true), ("ordinary", false)] {
        let job = &saved.jobs[&ci_job_id(handle)];
        assert_eq!(job.freeze_ready(), expected, "{handle}");
        let view = crate::http_views::job(&saved, job, "local", true).unwrap();
        assert_eq!(view["freeze_ready"].as_bool(), expected.then_some(true));
    }
}

#[test]
fn host_freeze_ready_list_does_not_mark_a_ci_job() {
    let dir = root();
    let config = HostConfig::parse(&format!(
        "{HOST}[forges.forgejo]\nkind = 'forgejo'\napi_url='http://unused/api/v1'\nrepositories=['owner/repo']\n\
         token_file='/t'\nfreeze_ready=['old-gate']\n"
    ))
    .unwrap();
    assert_eq!(config.only_forgejo().unwrap().freeze_ready, ["old-gate"]);
    let mut coordinator = open(dir.path(), config);
    let mut jobs = waiting(&["legacy"]);
    jobs[0].1.name = "old-gate".into();
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let job = &coordinator.state.jobs[&ci_job_id("legacy")];
    assert!(!job.freeze_ready());
}

#[test]
fn a_new_handle_is_queued_as_a_ci_container_job_in_the_ledger() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let problem = coordinator
        .place_ci_jobs(&waiting(&["h-1", "h-2"]), 5, FORGET_AFTER_MS)
        .unwrap();
    assert!(problem.is_none());
    let id = ci_job_id("h-1");
    let job = &coordinator.state.jobs[&id];
    assert_eq!((job.phase, job.name.as_str()), (Phase::Queued, "ci"));
    assert_eq!(job.priority, Some(200));
    assert!(!job.freeze_ready());
    assert!(job.figures_key().is_none());
    let mut keyed = job.clone();
    keyed.forgejo.as_mut().unwrap().repo_id = 42;
    keyed.ci.as_mut().unwrap().workflow_id = Some("checks.yml".into());
    let key = keyed.figures_key().unwrap();
    assert_eq!(
        key,
        crate::run_figures::FiguresKey::Ci {
            repo_id: 42,
            workflow: "checks.yml".into(),
            job: "ci".into()
        }
    );
    keyed.forgejo.as_mut().unwrap().r#ref = Some("another-branch".into());
    assert_eq!(keyed.figures_key(), Some(key));
    let mut ordinary = job.clone();
    ordinary.ci = None;
    assert!(!ordinary.freeze_ready());
    assert_eq!(job.source.project, "owner/repo");
    assert_eq!(coordinator.state.ci_handles["h-1"].job, id);
    assert_eq!(coordinator.state.ci_handles["h-2"].last_seen_ms, 5);
    // Both wait in the one ledger, in the order the poll listed them.
    assert_eq!(
        coordinator.state.ledger.waiting_ids(),
        [JobId::new(&id), JobId::new(ci_job_id("h-2"))]
    );
    // The job file and the one-file tree are what the runner starts it from.
    let file = wrq_core::JobFile::parse(&job.job_file).unwrap();
    let declared = file.job("ci").unwrap();
    assert_eq!(
        (declared.resources.cpus, declared.service.as_str()),
        (4, "job")
    );
    assert_eq!(declared.resources.memory.bytes(), 8 << 30);
    assert_eq!(declared.timeout, Duration::from_mins(182));
    let names: Vec<_> = std::fs::read_dir(&job.tree)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["compose.yml"]);
    let compose = std::fs::read_to_string(job.tree.join("compose.yml")).unwrap();
    assert_eq!(compose, job.ci.as_ref().unwrap().compose());
    // A client never sees the request, only the queue's facts.
    assert!(job.public().ci.is_none());
}

#[test]
fn a_ci_job_is_never_lent_tla_ids_even_after_a_restart() {
    let dir = root();
    let config = HostConfig::parse(
        "lend_tla_as_pool = true\n[cpus]\ngeneral = [0,1,2,3]\ntla = [8,9,10,11]\n\
         [memory]\ntotal = \"20GiB\"\nreserve = \"1GiB\"\n\
         [forges.forgejo]\nkind = 'forgejo'\napi_url = \"http://unused\"\nrepositories = [\"owner/repo\"]\n\
         token_file = \"/t\"\nconfig_dir = \"/cfg\"\nimage = \"runner:1\"\n\
         registration_file = \"/t\"\npoll_interval_secs = 1\n",
    )
    .unwrap();
    let mut coordinator = open(dir.path(), config.clone());
    let container = |name: &str, cpus| wrq_core::JobRequest {
        id: JobId::new(name),
        kind: wrq_core::JobKind::Container,
        priority: None,
        cpus: Some(cpus),
        memory_mib: Some(1024),
        size: None,
    };
    let mut full_submission = crate::fixtures::container_submission("full").unwrap();
    full_submission.job_file = full_submission.job_file.replace("cpus = 1", "cpus = 4");
    crate::fixtures::submit(&mut coordinator, full_submission, 0).unwrap();
    let full_admission = coordinator.state.ledger.admit_next().unwrap();
    assert_eq!(full_admission.id, JobId::new("full"));
    coordinator.state.jobs.get_mut("full").unwrap().phase = wrq_runner::Phase::Running;
    coordinator
        .place_ci_jobs(&waiting(&["h-1"]), 5, FORGET_AFTER_MS)
        .unwrap();
    assert!(coordinator.state.ledger.clone().admit_next().is_none());
    coordinator
        .state
        .ledger
        .submit(container("plain", 4))
        .unwrap();
    let borrower = coordinator.state.ledger.admit_next().unwrap();
    assert_eq!(borrower.id, JobId::new("plain"));
    assert!(borrower.tests_pool.unwrap().lent);
    assert!(coordinator.state.ledger.finish(&borrower.id));

    // Simulate a job already queued by a version that did not persist the CI exclusion.
    let ci_id = ci_job_id("h-1");
    assert!(coordinator.state.ledger.withdraw(&JobId::new(&ci_id)));
    coordinator
        .state
        .ledger
        .submit(container(&ci_id, 4))
        .unwrap();
    assert!(
        coordinator
            .state
            .ledger
            .clone()
            .admit_next()
            .unwrap()
            .tests_pool
            .unwrap()
            .lent
    );
    coordinator.save_when_due(true, 6).unwrap();
    drop(coordinator);
    let mut restarted = open(dir.path(), config);
    assert!(restarted.state.ledger.admit_next().is_none());
}

#[test]
fn a_handle_polled_again_or_after_a_restart_starts_nothing_new() {
    let dir = root();
    let config = host("http://unused", "/t", "/cfg");
    let mut coordinator = open(dir.path(), config.clone());
    coordinator
        .place_ci_jobs(&waiting(&["h-1", "h-2"]), 0, FORGET_AFTER_MS)
        .unwrap();
    let queued = coordinator.state.ledger.waiting_ids();
    assert!(coordinator
        .place_ci_jobs(&waiting(&["h-1", "h-2"]), 2000, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    assert_eq!(coordinator.state.ledger.waiting_ids(), queued);
    assert_eq!(coordinator.state.ci_handles["h-1"].last_seen_ms, 2000);
    drop(coordinator);

    let mut restarted = open(dir.path(), config);
    assert_eq!(restarted.state.jobs.len(), 2);
    assert!(restarted
        .place_ci_jobs(&waiting(&["h-1", "h-2", "h-3"]), 4000, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    assert_eq!(restarted.state.jobs.len(), 3);
    assert_eq!(restarted.state.ledger.waiting_ids().len(), 3);
}

#[test]
fn incomplete_poll_preserves_queued_jobs() {
    let dir = root();
    let fake = FakeForgejo::start(&["old"]);
    let config = host(&fake.url, &token_file(dir.path()), "/cfg");
    let mut coordinator = open(dir.path(), config.clone());
    let forgejo = config.only_forgejo().unwrap();
    coordinator
        .place_ci_jobs(&poll_all(forgejo).unwrap().0, 1, FORGET_AFTER_MS)
        .unwrap();
    *fake.fail.lock().unwrap() = Some(500);
    assert!(poll_all(forgejo).is_err());
    *fake.fail.lock().unwrap() = None;
    *fake.handles.lock().unwrap() = (0..50).map(|i| format!("handle-{i}")).collect();
    let (polled, complete) = poll_all(forgejo).unwrap();
    assert!(!complete);
    coordinator
        .apply_ci_poll(&polled, complete, FORGET_AFTER_MS + 2, FORGET_AFTER_MS)
        .unwrap();
    assert!(coordinator.state.jobs.contains_key(&ci_job_id("handle-0")));
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("old")].phase,
        Phase::Queued
    );
    assert_eq!(coordinator.state.ci_handles["old"].last_seen_ms, 1);
}

fn wait_for_poll(poller: &CiPoller) {
    let start = Instant::now();
    while !poller.poll_finished() {
        assert!(start.elapsed() < Duration::from_secs(4));
        std::thread::yield_now();
    }
}

fn drive_named_polls(
    poller: &mut dyn crate::forge_adapter::ForgePolling,
    coordinator: &mut Coordinator<SqliteStore>,
    now: u64,
    ready: impl Fn(&Coordinator<SqliteStore>) -> bool,
) {
    let start = Instant::now();
    while !ready(coordinator) {
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "named polls did not converge at {now}"
        );
        poller.step(coordinator, now);
        std::thread::yield_now();
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercise collisions, withdrawal and recovery in a single two-forge fixture"
)]
fn two_named_forgejo_polls_keep_identical_handles_separate() {
    use crate::forge_adapter::{ForgeLifecycle, Forgejo};

    let dir = root();
    let a = FakeForgejo::start(&["same"]);
    let b = FakeForgejo::start(&["same"]);
    *a.repository.lock().unwrap() = Some("owner/repo");
    *b.repository.lock().unwrap() = Some("other/repo");
    *a.task_body.lock().unwrap() = r#"{"workflow_runs":[{"id":7,"status":"success"}]}"#.into();

    let token = token_file(dir.path());
    let table = |name, url: &str| {
        format!(
            "[forges.{name}]\nkind='forgejo'\napi_url={url:?}\nrepositories=['owner/repo']\n\
         token_file={token:?}\nregistration_file={token:?}\npoll_interval_secs=1\n"
        )
    };
    let a_table = table("alpha", &a.url);
    let b_table = table("beta", &b.url);
    let text = format!("{HOST}{a_table}{b_table}{GITHUB_ONLY}");
    let mut coordinator = open(dir.path(), HostConfig::parse(&text).unwrap());
    let mut poller = Forgejo.poller();
    drive_named_polls(poller.as_mut(), &mut coordinator, 1, |c| {
        c.state.jobs.len() == 2
    });
    let id = |name| {
        coordinator
            .state
            .jobs
            .values()
            .find(|job| job.forgejo.as_ref().unwrap().forge_name.as_deref() == Some(name))
            .unwrap()
            .id
            .clone()
    };
    let (a_id, b_id) = (id("alpha"), id("beta"));
    assert_ne!(
        coordinator.state.jobs[&a_id]
            .ci
            .as_ref()
            .unwrap()
            .config_file,
        coordinator.state.jobs[&b_id]
            .ci
            .as_ref()
            .unwrap()
            .config_file,
    );

    drive_named_polls(poller.as_mut(), &mut coordinator, 1001, |c| {
        c.state
            .jobs
            .values()
            .all(|job| job.waiting_figures_key().is_some())
            && c.state
                .ci_handles
                .values()
                .all(|handle| handle.last_seen_ms == 1001)
    });
    let a_key = coordinator.state.jobs[&a_id].waiting_figures_key().unwrap();
    let b_key = coordinator.state.jobs[&b_id].waiting_figures_key().unwrap();
    assert_ne!(a_key, b_key);
    let b_source = coordinator.state.jobs[&b_id].forgejo.clone().unwrap();
    assert_eq!(b_source.project, "other/repo");
    assert_eq!(
        coordinator.state.jobs[&a_id]
            .forgejo
            .as_ref()
            .unwrap()
            .project,
        "owner/repo"
    );
    assert_eq!(b.repository_requests.load(Ordering::SeqCst), 1);

    a.handles.lock().unwrap().clear();
    *b.fail.lock().unwrap() = Some(500);
    let later = FORGET_AFTER_MS + 2001;
    drive_named_polls(poller.as_mut(), &mut coordinator, later, |c| {
        c.state.jobs[&a_id].phase == Phase::Ended
    });
    assert_eq!(coordinator.state.ledger.waiting_ids(), [JobId::new(&b_id)]);
    assert_eq!(
        coordinator.state.jobs[&b_id].forgejo.as_ref(),
        Some(&b_source)
    );
    assert_eq!(
        coordinator.state.ci_handles.values().next().unwrap().job,
        b_id
    );
    assert_eq!(coordinator.state.ci_handles.len(), 1);

    *b.fail.lock().unwrap() = None;
    a.handles.lock().unwrap().push("same".into());
    drive_named_polls(poller.as_mut(), &mut coordinator, later + 1000, |c| {
        c.state.jobs[&a_id].phase == Phase::Queued
    });
    drive_named_polls(poller.as_mut(), &mut coordinator, later + 2000, |c| {
        c.state.jobs[&a_id].waiting_figures_key().as_ref() == Some(&a_key)
    });
    assert_eq!(
        a.repository_requests.load(Ordering::SeqCst),
        1,
        "alpha reuses only alpha's cache"
    );
    assert_eq!(
        b.repository_requests.load(Ordering::SeqCst),
        1,
        "alpha's withdrawal does not invalidate beta's cache"
    );

    let restarted =
        settle_alpha_after_reload(coordinator, poller, &a_id, &text, &b_table, later + 3000);
    assert_eq!(restarted.state.jobs[&a_id].figures_key(), Some(a_key));
    assert_eq!(
        restarted.state.jobs[&b_id].waiting_figures_key(),
        Some(b_key)
    );
    assert_eq!(a.task_requests.load(Ordering::SeqCst), 1);
    assert_eq!(b.task_requests.load(Ordering::SeqCst), 0);
    assert_eq!(restarted.state.jobs[&b_id].phase, Phase::Queued);
}

fn settle_alpha_after_reload(
    mut coordinator: Coordinator<SqliteStore>,
    mut poller: Box<dyn crate::forge_adapter::ForgePolling>,
    a_id: &str,
    text: &str,
    b_table: &str,
    now: u64,
) -> Coordinator<SqliteStore> {
    use crate::forge_adapter::Forgejo;

    let root = coordinator.root.clone();
    let job_id = JobId::new(a_id);
    let admission = coordinator
        .state
        .ledger
        .admit_matching(|id| id == &job_id)
        .unwrap();
    let job = coordinator.state.jobs.get_mut(a_id).unwrap();
    job.record_admission(&admission, None, None);
    job.phase = Phase::Running;
    let path = root.join("host.toml");
    coordinator.config_path = Some(path.clone());
    std::fs::write(&path, format!("{HOST}{b_table}")).unwrap();
    coordinator.reload_config().unwrap();
    assert!(Forgejo::job_config(&coordinator.state, &coordinator.state.jobs[a_id]).is_none());
    poller.step(&mut coordinator, now);
    std::fs::write(&path, text).unwrap();
    coordinator.reload_config().unwrap();
    poller.finish();
    coordinator
        .store
        .save_as(&coordinator.state, "named_forge_test")
        .unwrap();
    drop(coordinator);

    let mut restarted = open(&root, HostConfig::parse(text).unwrap());
    let mut ended = serde_json::to_value(crate::pool_service_tests::ended_attempt()).unwrap();
    ended["id"] = serde_json::json!(a_id);
    ended["cleaned"] = true.into();
    ended["forgejo_task"] = serde_json::json!([7, "owner/repo"]);
    restarted
        .await_forgejo(a_id, serde_json::from_value(ended).unwrap())
        .unwrap();
    let start = Instant::now();
    while restarted.state.jobs[a_id].phase != Phase::Ended {
        assert!(start.elapsed() < Duration::from_secs(1));
        restarted.collect_forgejo_ends().unwrap();
        std::thread::yield_now();
    }
    assert_eq!(
        restarted.state.jobs[a_id].outcome,
        Some(wrq_runner::Outcome::Passed)
    );
    restarted
}

#[test]
fn old_single_forge_namespace_survives_restart_with_a_second_forge() {
    use crate::forge_adapter::Forgejo;

    let dir = root();
    let mut single = host("http://alpha.invalid", "/fixture", "/cfg");
    let alpha = single.forges.remove("forgejo").unwrap();
    single.forges.insert("alpha".into(), alpha);
    let mut coordinator = open(dir.path(), single.clone());
    coordinator
        .place_ci_jobs(&waiting(&["same"]), 1, FORGET_AFTER_MS)
        .unwrap();
    let legacy_id = ci_job_id("same");
    // Save the shape that predates the optional name and legacy namespace marker.
    coordinator.state.legacy_ci = crate::forge_adapter::LegacyCi::Unassigned;
    coordinator
        .state
        .jobs
        .get_mut(&legacy_id)
        .unwrap()
        .forgejo
        .as_mut()
        .unwrap()
        .forge_name = None;
    coordinator
        .store
        .save_as(&coordinator.state, "legacy_forge_test")
        .unwrap();
    drop(coordinator);

    let beta = host("http://beta.invalid", "/fixture", "/cfg")
        .forges
        .remove("forgejo")
        .unwrap();
    single.forges.insert("beta".into(), beta);
    let mut coordinator = open(dir.path(), single);
    let resolved =
        Forgejo::job_config(&coordinator.state, &coordinator.state.jobs[&legacy_id]).unwrap();
    assert_eq!(resolved.api_url, "http://alpha.invalid");
    coordinator
        .apply_named_ci_poll::<Forgejo>(Some("beta"), &[], true, 2, 1)
        .unwrap();
    assert_eq!(coordinator.state.jobs[&legacy_id].phase, Phase::Queued);
    coordinator
        .apply_named_ci_poll::<Forgejo>(Some("beta"), &waiting(&["same"]), true, 3, FORGET_AFTER_MS)
        .unwrap();
    let beta_handle = coordinator
        .state
        .ci_handles
        .iter()
        .find(|(_, known)| known.job != legacy_id)
        .unwrap()
        .0
        .clone();
    let problem = coordinator
        .apply_named_ci_poll::<Forgejo>(
            Some("alpha"),
            &waiting(&[&beta_handle]),
            true,
            4,
            FORGET_AFTER_MS,
        )
        .unwrap();
    assert!(problem.is_some());
    assert_eq!(coordinator.state.ci_handles[&beta_handle].last_seen_ms, 3);
    assert_eq!(coordinator.state.jobs[&legacy_id].phase, Phase::Ended);

    // A retained job uses its pinned host, even if another host now supplies intake.
    let mut pool = pool_with_ci(&["linux/amd64", "linux/amd64"], &[("0", "runner:first")]);
    pool.hosts
        .get_mut("1")
        .unwrap()
        .ledger
        .reload(coordinator.state.ledger.config().clone());
    let mut pinned = coordinator.state.jobs[&legacy_id].clone();
    pinned.host = Some("1".into());
    coordinator.state.pool = Some(pool);
    let resolved = Forgejo::job_config(&coordinator.state, &pinned).unwrap();
    assert_eq!(resolved.api_url, "http://alpha.invalid");
}

#[test]
fn poller_discards_failed_and_stale_polls() {
    let dir = root();
    let fake = FakeForgejo::start(&[]);
    let token = token_file(dir.path());
    let registration = dir.path().join("registration");
    std::fs::write(&registration, "registration").unwrap();
    let mut config = host(&fake.url, &token, "/cfg");
    config.forgejo_mut("forgejo").unwrap().registration_file =
        registration.to_string_lossy().into_owned();
    let mut coordinator = open(dir.path(), config);
    coordinator
        .place_ci_jobs(&waiting(&["old"]), 1, FORGET_AFTER_MS)
        .unwrap();
    let now = FORGET_AFTER_MS + 10;
    let mut poller = CiPoller::default();
    *fake.fail.lock().unwrap() = Some(500);
    poller.step(&mut coordinator, now);
    wait_for_poll(&poller);
    poller.step(&mut coordinator, now);
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("old")].phase,
        Phase::Queued
    );
    assert_eq!(coordinator.state.ci_handles["old"].last_seen_ms, 1);

    *fake.fail.lock().unwrap() = None;
    poller.step(&mut coordinator, now + 1000);
    wait_for_poll(&poller);
    std::fs::write(&token, "changed").unwrap();
    poller.step(&mut coordinator, now + 1000);
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("old")].phase,
        Phase::Queued
    );
    assert_eq!(coordinator.state.ci_handles["old"].last_seen_ms, 1);
    poller.finish();
}

#[test]
fn token_change_during_poll_is_incomplete() {
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let token = token_file(dir.path());
    let config = host(
        &format!("http://{}", listener.local_addr().unwrap()),
        &token,
        "/cfg",
    );
    let (received_tx, received_rx) = std::sync::mpsc::channel();
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0; 4096];
        assert!(stream.read(&mut buffer).unwrap() > 0);
        received_tx.send(()).unwrap();
        reply_rx.recv().unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]")
            .unwrap();
    });
    let poll = std::thread::spawn(move || poll_all(config.only_forgejo().unwrap()));
    received_rx.recv().unwrap();
    std::fs::write(&token, "changed").unwrap();
    reply_tx.send(()).unwrap();
    assert!(poll.join().unwrap().is_err());
    server.join().unwrap();
}

#[test]
fn missing_waiting_handle_cancels_only_queued_jobs() {
    let dir = root();
    let fake = FakeForgejo::start(&["gone", "kept", "running"]);
    let config = host(&fake.url, &token_file(dir.path()), "/cfg");
    let mut coordinator = open(dir.path(), config.clone());
    let poll = || poll_all(config.only_forgejo().unwrap()).unwrap().0;
    coordinator
        .place_ci_jobs(&poll(), 0, FORGET_AFTER_MS)
        .unwrap();
    coordinator
        .state
        .jobs
        .get_mut(&ci_job_id("running"))
        .unwrap()
        .phase = Phase::Running;
    *fake.handles.lock().unwrap() = vec!["kept".into()];
    coordinator
        .place_ci_jobs(&poll(), 1, FORGET_AFTER_MS)
        .unwrap();
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("gone")].phase,
        Phase::Ended
    );
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("kept")].phase,
        Phase::Queued
    );
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("running")].phase,
        Phase::Running
    );
    assert!(!coordinator
        .state
        .ledger
        .waiting_ids()
        .contains(&JobId::new(ci_job_id("gone"))));
}

#[test]
fn stale_omission_can_requeue_after_restart_but_manual_cancel_cannot() {
    let dir = root();
    let fake = FakeForgejo::start(&["expired"]);
    let config = host(&fake.url, &token_file(dir.path()), "/cfg");
    let poll = || poll_all(config.only_forgejo().unwrap()).unwrap().0;
    let mut coordinator = open(dir.path(), config.clone());
    coordinator.place_ci_jobs(&poll(), 1, 1000).unwrap();
    *fake.handles.lock().unwrap() = ["kept", "omitted", "expired", "manual"]
        .map(str::to_owned)
        .to_vec();
    coordinator.place_ci_jobs(&poll(), 2, 1000).unwrap();
    let manual = ci_job_id("manual");
    coordinator.cancel(&manual, 2).unwrap();
    *fake.handles.lock().unwrap() = vec!["kept".into(), "omitted".into()];
    coordinator.place_ci_jobs(&poll(), 1000, 1000).unwrap();
    *fake.handles.lock().unwrap() = vec!["kept".into(), "manual".into()];
    coordinator.place_ci_jobs(&poll(), 1002, 1000).unwrap();
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("omitted")].phase,
        Phase::Ended
    );
    assert!(!coordinator.state.ci_handles.contains_key("expired"));
    drop(coordinator);
    let mut coordinator = open(dir.path(), config.clone());
    *fake.handles.lock().unwrap() = ["kept", "omitted", "expired", "manual"]
        .map(str::to_owned)
        .to_vec();
    for now in 1003..1005 {
        coordinator.place_ci_jobs(&poll(), now, 1000).unwrap();
    }
    let queued = coordinator.state.ledger.waiting_ids();
    assert_eq!(queued.len(), 3);
    for handle in ["kept", "omitted", "expired"] {
        let id = ci_job_id(handle);
        assert!(queued.contains(&JobId::new(&id)));
        assert_eq!(coordinator.state.jobs[&id].phase, Phase::Queued);
        assert!(coordinator.state.jobs[&id].outcome.is_none());
    }
    assert_eq!(coordinator.state.jobs[&manual].phase, Phase::Ended);
}

#[test]
fn stale_omission_requeues_after_ended_job_retention_with_handle_still_recorded() {
    let dir = root();
    let fake = FakeForgejo::start(&["omitted", "manual"]);
    let config = host(&fake.url, &token_file(dir.path()), "/cfg");
    let poll = || poll_all(config.only_forgejo().unwrap()).unwrap().0;
    let mut coordinator = open(dir.path(), config.clone());
    coordinator.place_ci_jobs(&poll(), 1, 1000).unwrap();
    coordinator.cancel(&ci_job_id("manual"), 2).unwrap();
    fake.handles.lock().unwrap().clear();
    coordinator.place_ci_jobs(&poll(), 3, 1000).unwrap();
    assert_eq!(coordinator.state.forget_ended_beyond(0, None), 2);
    assert_eq!(coordinator.state.ci_handles.len(), 2);
    assert_eq!(coordinator.state.jobs.len(), 0);
    coordinator
        .store
        .save_as(&coordinator.state, "retention_test")
        .unwrap();
    drop(coordinator);

    let mut coordinator = open(dir.path(), config.clone());
    *fake.handles.lock().unwrap() = ["omitted", "manual"].map(str::to_owned).to_vec();
    coordinator.place_ci_jobs(&poll(), 4, 1000).unwrap();
    assert_eq!(
        coordinator.state.ledger.waiting_ids(),
        [JobId::new(ci_job_id("omitted"))]
    );
    assert_eq!(coordinator.state.jobs.len(), 1);
}

#[test]
fn an_expired_manually_cancelled_handle_is_not_run_again() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    coordinator
        .place_ci_jobs(&waiting(&["h-1"]), 0, 1000)
        .unwrap();
    coordinator.cancel(&ci_job_id("h-1"), 1).unwrap();
    coordinator.place_ci_jobs(&[], 999, 1000).unwrap();
    assert!(coordinator.state.ci_handles.contains_key("h-1"));
    coordinator.place_ci_jobs(&[], 1000, 1000).unwrap();
    assert!(coordinator.state.ci_handles.is_empty());
    // Seen again, the handle is recorded again; its job id exists, so nothing is queued twice.
    assert!(coordinator
        .place_ci_jobs(&waiting(&["h-1"]), 1001, 1000)
        .unwrap()
        .is_none());
    assert_eq!(coordinator.state.ci_handles["h-1"].last_seen_ms, 1001);
    assert_eq!(coordinator.state.jobs.len(), 1);
    assert!(coordinator.state.ledger.waiting_ids().is_empty());
}

#[test]
fn a_handle_that_cannot_be_queued_is_reported_and_does_not_hold_up_the_others() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let problem = coordinator
        .place_ci_jobs(&waiting(&["-bad", "good", "a b"]), 0, FORGET_AFTER_MS)
        .unwrap()
        .unwrap();
    assert!(problem.to_string().contains("opaque token"), "{problem}");
    assert!(coordinator.state.ci_handles.contains_key("good"));
    assert_eq!(coordinator.state.ci_handles.len(), 1);
    assert!(!coordinator.state.jobs.contains_key(&ci_job_id("-bad")));

    // A host that can never fit the default profile refuses the job and records nothing.
    let mut text = HOST.replace("[0,1,2,3]", "[0,1]");
    text.push_str(
        "[forges.forgejo]\nkind = 'forgejo'\napi_url = \"u\"\nrepositories = [\"owner/repo\"]\ntoken_file = \"/t\"\n",
    );
    let other = root();
    let mut tight = open(other.path(), HostConfig::parse(&text).unwrap());
    let problem = tight
        .place_ci_jobs(&waiting(&["big"]), 0, FORGET_AFTER_MS)
        .unwrap()
        .unwrap();
    assert!(
        problem.to_string().contains("more than the host can give"),
        "{problem}"
    );
    assert!(tight.state.ci_handles.is_empty() && tight.state.jobs.is_empty());
}

#[test]
fn pool_forgejo_named_registration_poll_needs_only_the_token() {
    let dir = root();
    let fake = FakeForgejo::start(&["waiting"]);
    let mut config = host(&fake.url, &token_file(dir.path()), "/cfg");
    let forge = config.forgejo_mut("forgejo").unwrap();
    forge.registration_file = dir.path().join("absent").display().to_string();
    forge.registration_secret = Some("ci-card".into());
    let (jobs, complete) = poll_all(forge).unwrap();
    assert!(complete);
    assert_eq!(jobs[0].1.handle, "waiting");
}

#[test]
fn without_a_forgejo_table_a_poll_places_nothing() {
    let dir = root();
    let mut coordinator = open(dir.path(), HostConfig::parse(HOST).unwrap());
    assert!(coordinator
        .place_ci_jobs(&waiting(&["h"]), 0, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    assert!(coordinator.state.jobs.is_empty() && coordinator.state.ci_handles.is_empty());
    let mut poller = CiPoller::default();
    poller.step(&mut coordinator, 0);
    poller.finish();
}

/// A pool of hosts on the given platforms; those named in `ci` carry a `forgejo` table with the
/// given runner image.
fn pool_with_ci(platforms: &[&str], ci: &[(&str, &str)]) -> wrq_core::Pool {
    let mut pool = crate::pool_config_tests::pool(platforms);
    for (name, host) in &mut pool.hosts {
        let forgejo = ci.iter().find(|(host, _)| host == name).map_or_else(String::new, |(_, image)| {
            format!("[forges.forgejo]\nkind = 'forgejo'\napi_url=\"u\"\nrepositories=[\"owner/repo\"]\ntoken_file=\"/t\"\nimage={image:?}\n")
        });
        let text = format!(
            "[cpus]\ntla=[0]\ngeneral=[1,2,3,4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n{forgejo}"
        );
        host.ledger.reload(HostConfig::parse(&text).unwrap());
    }
    pool
}

fn open_pool(dir: &Path, pool: wrq_core::Pool) -> Coordinator<SqliteStore> {
    Coordinator::open_pool(
        SqliteStore::open(&dir.join("state.sqlite")).unwrap(),
        dir.into(),
        pool,
        120_000,
    )
    .unwrap()
}

#[test]
fn pool_intake_reserves_only_the_forgejo_pin_and_records_only_success() {
    use crate::runner_transport::{RunnerClient, RunnerReply, RunnerRequest};
    struct PinRunner;
    impl RunnerClient for PinRunner {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            anyhow::ensure!(
                request.expected_host.as_deref() == Some("1"),
                "wrong Forgejo pin"
            );
            Ok(RunnerReply {
                host: Some("1".into()),
                ..RunnerReply::default()
            })
        }
    }
    let dir = root();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", dir.path());
    let mut coordinator = open_pool(
        dir.path(),
        pool_with_ci(&["linux/amd64", "linux/amd64"], &[("1", "runner:b")]),
    );
    let jobs = waiting(&["h"]);
    coordinator
        .runners
        .insert("1".into(), std::sync::Arc::new(PinRunner));
    assert!(coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    assert!(coordinator.state.ci_handles.is_empty());
    let remotes = coordinator.runners.clone();
    let started = std::time::Instant::now();
    while coordinator.state.ci_handles.is_empty() {
        assert!(started.elapsed() < Duration::from_secs(2));
        coordinator.advance_pool_intake(&remotes, 2).unwrap();
        std::thread::yield_now();
    }
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("h")].host.as_deref(),
        Some("1")
    );
}

#[test]
fn pool_intake_forgejo_handle_withdrawn_before_reserve_completes() {
    forgejo_intake_refused(true);
}

#[test]
fn pool_intake_forgejo_save_failure_rolls_back_handle() {
    forgejo_intake_refused(false);
}

fn forgejo_intake_refused(withdrawn: bool) {
    struct Runner;
    impl crate::runner_transport::RunnerClient for Runner {
        fn call(
            &self,
            request: &crate::runner_transport::RunnerRequest,
        ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
            Ok(crate::runner_transport::RunnerReply {
                host: request.expected_host.clone(),
                ..Default::default()
            })
        }
    }
    let dir = root();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", dir.path());
    let mut coordinator = open_pool(
        dir.path(),
        pool_with_ci(&["linux/amd64"], &[("0", "runner:a")]),
    );
    coordinator.runners.insert("0".into(), Arc::new(Runner));
    let remotes = coordinator.runners.clone();
    coordinator
        .place_ci_jobs(&waiting(&["h"]), 0, FORGET_AFTER_MS)
        .unwrap();
    if withdrawn {
        coordinator.place_ci_jobs(&[], 1, FORGET_AFTER_MS).unwrap();
    } else {
        rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap()
            .execute_batch("CREATE TRIGGER fail_save BEFORE UPDATE ON state BEGIN SELECT RAISE(ABORT, 'failed enqueue'); END;").unwrap();
    }
    let mut tasks = crate::pool_service::Tasks::new();
    let start = Instant::now();
    while coordinator.deferred_intake.is_some() {
        assert!(start.elapsed() < Duration::from_secs(2));
        crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 2).unwrap();
        std::thread::yield_now();
    }
    assert!(coordinator.state.ci_handles.is_empty());
    assert!(coordinator.state.jobs.is_empty());
}

const GITHUB_ONLY: &str = "[forges.cloud]\nkind='github'\nrepositories=['owner/repo']\ntoken_file='/unused'\njob_label='wrq-ci'\nimage='example.invalid/actions-runner:current'\n";

#[test]
fn github_forge_does_not_change_the_single_forgejo_namespace() {
    use crate::forge_adapter::{ForgeAdapter, Forgejo};

    let dir = root();
    let mut config = host("http://forgejo.invalid", "/unused", "/cfg");
    config.forgejo_mut("forgejo").unwrap().freeze_cap_secs = 30.try_into().unwrap();
    config.forges.extend(
        HostConfig::parse(&format!("{HOST}{GITHUB_ONLY}"))
            .unwrap()
            .forges,
    );
    let mut coordinator = open(dir.path(), config);
    assert_eq!(Forgejo::default_name(&coordinator.state), Some("forgejo"));
    assert_eq!(coordinator.state.legacy_ci.name(), Some("forgejo"));
    assert!(Forgejo::settings_for(&coordinator.state, Some("cloud")).is_none());
    let config = coordinator.state.ledger.config();
    assert_eq!(config.ci_freeze_cap_secs(), 30);
    assert_eq!(config.ci_freeze_cap_secs_for(Some("forgejo")), 30);
    assert_eq!(config.ci_freeze_cap_secs_for(Some("cloud")), 120);
    coordinator
        .place_ci_jobs(&waiting(&["same"]), 1, FORGET_AFTER_MS)
        .unwrap();
    let job = &coordinator.state.jobs[&ci_job_id("same")];
    assert_eq!(
        Forgejo::job_config(&coordinator.state, job)
            .unwrap()
            .freeze_cap_secs
            .get(),
        30
    );
}

#[test]
fn github_forge_only_host_does_not_mask_later_forgejo_host() {
    let dir = root();
    let mut pool = pool_with_ci(&["linux/amd64", "linux/arm64"], &[("1", "runner:b")]);
    let mut first = pool.hosts["0"].ledger.config().clone();
    first.forges = HostConfig::parse(&format!("{HOST}{GITHUB_ONLY}"))
        .unwrap()
        .forges;
    pool.hosts.get_mut("0").unwrap().ledger.reload(first);
    let mut coordinator = open_pool(dir.path(), pool);
    coordinator
        .place_ci_jobs(&waiting(&["same"]), 1, FORGET_AFTER_MS)
        .unwrap();
    let job = &coordinator.state.jobs[&ci_job_id("same")];
    assert_eq!(job.host.as_deref(), Some("1"));
    assert_eq!(job.ci.as_ref().unwrap().image, "runner:b");
}

#[test]
fn a_ci_job_is_queued_in_a_pool_pinned_to_the_platform_of_the_host_that_has_the_ci_settings() {
    let dir = root();
    let mut coordinator = open_pool(
        dir.path(),
        pool_with_ci(&["linux/amd64"], &[("0", "runner:a")]),
    );
    assert!(coordinator
        .place_ci_jobs(&waiting(&["h"]), 0, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    assert_eq!(
        coordinator.state.pool.as_ref().unwrap().waiting_ids(),
        [JobId::new(ci_job_id("h"))]
    );
    // Hosts of several platforms need a platform for every container job; the CI job names its
    // host's, so it is placed, and a host without the settings is not asked to run it.
    let mixed = root();
    let mut coordinator = open_pool(
        mixed.path(),
        pool_with_ci(&["linux/amd64", "linux/arm64"], &[("1", "runner:b")]),
    );
    assert!(coordinator
        .place_ci_jobs(&waiting(&["h"]), 0, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    let job = &coordinator.state.jobs[&ci_job_id("h")];
    assert_eq!(job.host.as_deref(), Some("1"));
    assert_eq!(
        job.platforms.as_deref(),
        Some(&["linux/arm64".to_owned()][..])
    );
    assert_eq!(job.ci.as_ref().unwrap().image, "runner:b");
}

#[test]
fn a_ci_job_never_runs_on_another_host_than_the_one_whose_settings_it_froze() {
    let dir = root();
    // Two hosts of one platform with different CI settings; only the first with a table is used.
    let mut coordinator = open_pool(
        dir.path(),
        pool_with_ci(
            &["linux/amd64", "linux/amd64"],
            &[("0", "runner:a"), ("1", "runner:b")],
        ),
    );
    let pool = |coordinator: &mut Coordinator<SqliteStore>| coordinator.state.pool.take().unwrap();
    let mut held = pool(&mut coordinator);
    let holder = wrq_core::JobRequest {
        id: JobId::new("holder"),
        kind: wrq_core::JobKind::Container,
        priority: None,
        cpus: Some(4),
        memory_mib: Some(128),
        size: None,
    };
    held.submit(wrq_core::PoolJob {
        source: None,
        name: None,
        request: holder,
        platforms: None,
        volumes: std::collections::BTreeSet::new(),
        pinned: Some("0".into()),
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    })
    .unwrap();
    assert_eq!(held.admit_next(|_| true).unwrap().host, "0");
    coordinator.state.pool = Some(held);

    coordinator
        .place_ci_jobs(&waiting(&["h"]), 0, FORGET_AFTER_MS)
        .unwrap();
    let job = &coordinator.state.jobs[&ci_job_id("h")];
    assert_eq!(job.ci.as_ref().unwrap().image, "runner:a");
    assert_eq!(job.host.as_deref(), Some("0"));
    // Host 1 is idle and has room, yet the job waits for host 0.
    let pool = coordinator.state.pool.as_mut().unwrap();
    assert!(pool.admit_next(|_| true).is_none());
    assert!(pool.finish(&JobId::new("holder")));
    let admitted = pool.admit_next(|_| true).unwrap();
    assert_eq!(
        (admitted.host.as_str(), admitted.admission.id),
        ("0", JobId::new(ci_job_id("h")))
    );
}

#[test]
fn pooled_ci_rejects_profiles_that_need_forbidden_lent_cpus() {
    for opt_in in [false, true] {
        let dir = root();
        let mut config = pool_with_ci(&["linux/amd64"], &[("0", "runner:a")]);
        let host = config.hosts.get_mut("0").unwrap();
        let mut lending = HostConfig::parse(
            "lend_tla_as_pool=true\n[cpus]\ngeneral=[0,1]\ntla=[4,5,6,7]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n",
        ).unwrap();
        lending.lend_ci_as_pool = opt_in;
        lending.forges.clone_from(&host.ledger.config().forges);
        host.ledger.reload(lending);
        let mut coordinator = open_pool(dir.path(), config);
        let result = coordinator.place_ci_jobs(&waiting(&["lent"]), 1, FORGET_AFTER_MS);
        let pool = coordinator.state.pool.as_mut().unwrap();
        if opt_in {
            assert!(result.unwrap().is_none());
            assert_ci_lending(pool.clone(), &JobId::new(ci_job_id("lent")), true);
        } else {
            assert!(result.unwrap().unwrap().to_string().contains("no host"));
            assert!(pool.waiting_ids().is_empty());
            assert!(coordinator.state.jobs.is_empty());
        }
    }
}

#[test]
fn pooled_ci_lending_requires_host_opt_in_after_restart() {
    for opt_in in [false, true] {
        let dir = root();
        let mut config = pool_with_ci(&["linux/amd64"], &[("0", "runner:a")]);
        let host = config.hosts.get_mut("0").unwrap();
        let mut lending = HostConfig::parse(
            "lend_tla_as_pool=true\n[cpus]\ngeneral=[0,1,2,3]\ntla=[4,5,6,7]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n",
        ).unwrap();
        lending.lend_ci_as_pool = opt_in;
        lending.forges.clone_from(&host.ledger.config().forges);
        host.ledger.reload(lending);
        let mut coordinator = open_pool(dir.path(), config.clone());
        let mut filler_submission = crate::fixtures::container_submission("filler").unwrap();
        filler_submission.job_file = filler_submission.job_file.replace("cpus = 1", "cpus = 4");
        crate::fixtures::submit(&mut coordinator, filler_submission, 0).unwrap();
        let pool = coordinator.state.pool.as_mut().unwrap();
        assert!(pool.withdraw(&JobId::new("filler")));
        pool.submit(wrq_core::PoolJob {
            source: None,
            name: None,
            request: wrq_core::JobRequest {
                id: JobId::new("filler"),
                kind: wrq_core::JobKind::Container,
                priority: None,
                cpus: Some(4),
                memory_mib: Some(128),
                size: None,
            },
            platforms: None,
            volumes: Default::default(),
            pinned: Some("0".into()),
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            requires_privileged: false,
            ci: false,
        })
        .unwrap();
        assert!(
            !pool
                .admit_next(|_| true)
                .unwrap()
                .admission
                .tests_pool
                .unwrap()
                .lent
        );
        let filler_job = coordinator.state.jobs.get_mut("filler").unwrap();
        filler_job.phase = wrq_runner::Phase::Running;
        filler_job.host = Some("0".into());
        coordinator
            .place_ci_jobs(&waiting(&["lent"]), 1, FORGET_AFTER_MS)
            .unwrap();
        let id = JobId::new(ci_job_id("lent"));
        let pool = coordinator.state.pool.as_mut().unwrap();
        assert_ci_lending(pool.clone(), &id, opt_in);

        // Simulate an older coordinator saving the queue without the marker. Exercise
        // both a waiting record and one retained for retry of a refused start.
        if opt_in {
            assert_eq!(pool.admit_selected(|_, _| true).unwrap().admission.id, id);
            let ci_job = coordinator.state.jobs.get_mut(&id.to_string()).unwrap();
            ci_job.phase = wrq_runner::Phase::Running;
            ci_job.host = Some("0".into());
        }
        let pool = coordinator.state.pool.as_mut().unwrap();
        let mut saved = serde_json::to_value(pool).unwrap();
        let queued = if opt_in {
            &mut saved["pending_starts"][id.to_string()][0]
        } else {
            &mut saved["waiting"][0]
        };
        assert_eq!(
            queued.as_object_mut().unwrap().remove("ci"),
            Some(true.into())
        );
        coordinator.state.pool = Some(serde_json::from_value(saved).unwrap());
        coordinator
            .store
            .save_as(&coordinator.state, "legacy_ci_pool")
            .unwrap();
        drop(coordinator);

        let mut restarted = open_pool(dir.path(), config);
        let mut pool = restarted.state.pool.take().unwrap();
        if opt_in {
            assert!(pool.retry_refused_start(&id));
            assert_eq!(
                serde_json::to_value(&pool).unwrap()["waiting"][0]["ci"],
                true
            );
        }
        assert_ci_lending(pool, &id, opt_in);
    }
}

fn assert_ci_lending(mut pool: wrq_core::Pool, id: &JobId, opt_in: bool) {
    let placed = pool.admit_next(|_| true);
    if opt_in {
        let adm = placed.unwrap().admission;
        assert_eq!(&adm.id, id);
        let share = adm.tests_pool.unwrap();
        assert!(share.lent);
        assert_eq!(share.ids, [4, 5, 6, 7]);
    } else {
        assert!(
            placed.is_none(),
            "CI job borrowed without opt-in: {placed:?}"
        );
        assert_eq!(pool.waiting_ids(), std::slice::from_ref(id));
        assert!(pool.finish(&JobId::new("filler")));
        let admitted = pool.admit_next(|_| true).unwrap().admission;
        assert_eq!(&admitted.id, id);
        let share = admitted.tests_pool.unwrap();
        assert!(!share.lent);
        assert_eq!(share.ids, [0, 1, 2, 3]);
    }
}

fn private_file(path: &Path, mode: u32, text: &str) {
    let _removed = std::fs::remove_file(path);
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn pooled_ci_configs_share_the_cpuset_and_limit_each_profile() {
    let dir = root();
    let registration = dir.path().join("registration");
    private_file(&registration, 0o600, &runner_json());
    let config = host("u", "/t", &dir.path().join("cfg").to_string_lossy());
    let mut forgejo = config.only_forgejo().unwrap().clone();
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    for (handle, cpus) in [("a", 2), ("b", 4)] {
        let profile = CiProfile {
            cpus,
            memory_mib: 8192,
        };
        let request = ci_job_request(handle, "owner/repo", profile, &forgejo).unwrap();
        crate::forgejo_ci::prepare_with_source(
            &request,
            &Registration::read(&request.registration_file).unwrap(),
            &[2, 3, 4, 5],
            "network",
            ("ci-j", "r1", "host"),
            None,
            Some(cpus),
        )
        .unwrap();
        let written = std::fs::read_to_string(&request.config_file).unwrap();
        assert!(
            written.contains("--cpuset-cpus 2,3,4,5 --memory 8192m"),
            "{written}"
        );
        assert!(written.contains(&format!("--cpus {cpus}")), "{written}");
    }
}

#[test]
fn the_config_is_written_for_the_pinned_cpus_readable_by_its_owner_only() {
    let dir = root();
    let registration = dir.path().join("registration");
    private_file(&registration, 0o600, &runner_json());
    let config = host("u", "/t", &dir.path().join("cfg/nested").to_string_lossy());
    let mut forgejo = config.only_forgejo().unwrap().clone();
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    let request = ci_job_request("h", "owner/repo", CiProfile::DEFAULT, &forgejo).unwrap();
    prepare(&request, &[2, 3, 5, 6], "network", ("ci-j", "r1", "host")).unwrap();
    let written: serde_norway::Value =
        serde_norway::from_str(&std::fs::read_to_string(&request.config_file).unwrap()).unwrap();
    assert_eq!(
        written["container"]["options"],
        "--cpuset-cpus 2,3,5,6 --memory 8192m --label wrq.managed=true --label wrq.component=ci-task \
         --label wrq.job=ci-j --label wrq.runner=r1 --label wrq.host=host -v wrq-tools:/opt/wrq/tools -e WRQ_TOOLS_MAX_BYTES=42949672960"
    );
    assert_eq!(mode(&request.config_file), 0o600);
    // A config left by an earlier start with wider permissions is narrowed, not trusted.
    std::fs::set_permissions(&request.config_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    prepare(&request, &[0], "network", ("ci-j", "r1", "host")).unwrap();
    assert!(std::fs::read_to_string(&request.config_file)
        .unwrap()
        .contains("--cpuset-cpus 0 "));
    assert_eq!(mode(&request.config_file), 0o600);
    // A directory that cannot be made is an error naming what failed, not a panic.
    std::fs::write(dir.path().join("file"), "").unwrap();
    let mut blocked = request.clone();
    blocked.config_file = dir.path().join("file/inside.yaml");
    let error = prepare(&blocked, &[0], "network", ("ci-j", "r1", "host")).unwrap_err();
    assert!(error.to_string().contains("config directory"), "{error}");
}

#[test]
fn a_registration_that_is_not_a_private_regular_file_is_refused_before_anything_is_written() {
    let dir = root();
    let registration = dir.path().join("registration");
    let config = host("u", "/t", &dir.path().join("cfg").to_string_lossy());
    let mut forgejo = config.only_forgejo().unwrap().clone();
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    let request = ci_job_request("h", "owner/repo", CiProfile::DEFAULT, &forgejo).unwrap();
    let refused = |request: &crate::forgejo_job::CiJobRequest| {
        let error = prepare(request, &[0], "network", ("ci-j", "r1", "host")).unwrap_err();
        assert!(error.to_string().contains("mode 600"), "{error}");
        assert!(!format!("{error:#}").contains("secret-value"), "{error:#}");
        assert!(!request.config_file.exists());
    };
    refused(&request); // missing
    for wide in [0o644, 0o640, 0o400, 0o700] {
        private_file(&registration, wide, "secret-value");
        refused(&request);
    }
    std::fs::remove_file(&registration).unwrap();
    std::fs::create_dir(&registration).unwrap();
    std::fs::set_permissions(&registration, std::fs::Permissions::from_mode(0o600)).unwrap();
    refused(&request); // a directory
    std::fs::remove_dir(&registration).unwrap();
    private_file(&registration, 0o600, &runner_json());
    prepare(&request, &[0], "network", ("ci-j", "r1", "host")).unwrap();
}

#[test]
fn a_malformed_registration_is_refused_with_its_line_before_anything_is_written() {
    let dir = root();
    let registration = dir.path().join("registration");
    private_file(
        &registration,
        0o600,
        &format!("server:\n  connections: [{TOKEN}\n"),
    );
    let config = host("u", "/t", &dir.path().join("cfg").to_string_lossy());
    let mut forgejo = config.only_forgejo().unwrap().clone();
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    let request = ci_job_request("h", "owner/repo", CiProfile::DEFAULT, &forgejo).unwrap();
    let Err(error) = prepare(&request, &[0], "network", ("ci-j", "r1", "host")) else {
        panic!("a malformed registration was accepted");
    };
    assert!(error.to_string().contains("malformed"), "{error:#}");
    assert!(error.to_string().contains("line 3"), "{error:#}");
    assert!(!format!("{error:#}").contains(TOKEN));
    assert!(!request.config_file.exists());
}

#[test]
fn a_connections_registration_goes_into_the_private_config_and_is_not_copied_as_runner() {
    let dir = root();
    let registration = dir.path().join("registration");
    private_file(&registration, 0o600, &connections());
    let config = host("u", "/t", &dir.path().join("cfg").to_string_lossy());
    let mut forgejo = config.only_forgejo().unwrap().clone();
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    forgejo.job_label = Some("wrq-ci".to_owned());
    let request = ci_job_request("h", "owner/repo", CiProfile::DEFAULT, &forgejo).unwrap();
    let prepared = prepare(&request, &[0], "network", ("ci-j", "r1", "host")).unwrap();
    assert!(prepared.config_has_token);
    let targets: Vec<_> = prepared
        .files
        .iter()
        .map(|(_, target)| target.as_str())
        .collect();
    assert_eq!(targets, ["/data/config.yaml"]);
    let written: serde_norway::Value =
        serde_norway::from_str(&std::fs::read_to_string(&request.config_file).unwrap()).unwrap();
    assert_eq!(written["server"]["connections"]["forgejo"]["token"], TOKEN);
    assert_eq!(
        written["server"]["connections"]["forgejo"]["labels"][0],
        "wrq-ci:docker://docker.io/library/node:lts-trixie"
    );
    assert_eq!(mode(&request.config_file), 0o600);
    // The `.runner` format keeps its file and puts no token in the config.
    private_file(&registration, 0o600, &runner_json());
    let request = ci_job_request("h", "owner/repo", CiProfile::DEFAULT, &forgejo).unwrap();
    let prepared = prepare(&request, &[0], "network", ("ci-j", "r1", "host")).unwrap();
    assert!(!prepared.config_has_token);
    assert_eq!(prepared.files.len(), 2);
    assert!(!std::fs::read_to_string(&request.config_file)
        .unwrap()
        .contains(TOKEN));
}

#[test]
fn the_token_of_a_connections_registration_reaches_no_docker_call() {
    use crate::forgejo_ci::Prepared;
    use wrq_core::JobFile;
    use wrq_runner::{RunRequest, Runner, RunnerConfig};
    let fake = wrq_runner::MockEngine::install();
    let dir = root();
    let registration = dir.path().join("registration");
    private_file(&registration, 0o600, &connections());
    let config = host("u", "/t", &dir.path().join("cfg").to_string_lossy());
    let mut forgejo = config.only_forgejo().unwrap().clone();
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    let request = ci_job_request("h", "owner/repo", CiProfile::DEFAULT, &forgejo).unwrap();
    let Prepared { files, .. } =
        prepare(&request, &[0], "network", ("ci-j", "r1", "host")).unwrap();
    let tree = dir.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    // The fake Docker models no `forgejo-runner`: the same service sleeps in its place.
    std::fs::write(
        tree.join(crate::forgejo_job::COMPOSE_FILE),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = JobFile::parse(&request.job_file()).unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: format!("forgejo-token-{}", std::process::id()),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let attempt = runner
        .start_forgejo_with_files(
            RunRequest {
                id: "token",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0, 1, 2, 3],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &files,
        )
        .unwrap();
    let calls = fake.calls();
    assert_ne!(calls.len(), 0);
    assert!(
        calls
            .iter()
            .all(|call| !format!("{call:?}").contains(TOKEN)),
        "{calls:?}"
    );
    assert_eq!(attempt.phase, Phase::Running);
    runner.cancel("token").unwrap();
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
fn a_problem_is_reported_once_per_change() {
    let mut poller = CiPoller::default();
    let say =
        |poller: &mut CiPoller, problem: Option<&str>| poller.changed(problem.map(str::to_owned));
    assert_eq!(say(&mut poller, None), None);
    assert_eq!(
        say(&mut poller, Some("HTTP 500")).as_deref(),
        Some("wrq: Forgejo poll: HTTP 500")
    );
    assert_eq!(say(&mut poller, Some("HTTP 500")), None);
    assert!(say(&mut poller, Some("HTTP 502")).is_some());
    assert_eq!(
        say(&mut poller, None).as_deref(),
        Some("wrq: Forgejo poll recovered")
    );
    assert_eq!(say(&mut poller, None), None);
}

/// The route a fake Forgejo serves: one repository's, or the instance's admin route.
pub(crate) const REPOSITORY_ROUTE: &str = "/repos/owner/repo/actions/runners/jobs";
pub(crate) const INSTANCE_ROUTE: &str = "/admin/actions/runners/jobs";

/// A fake Forgejo that answers every request to its route with the current list of waiting
/// handles (all of repository 42), or the status in `fail`, and counts the requests it served.
pub(crate) struct FakeForgejo {
    pub(crate) url: String,
    pub(crate) handles: Arc<Mutex<Vec<String>>>,
    pub(crate) fail: Arc<Mutex<Option<u16>>>,
    pub(crate) requests: Arc<AtomicUsize>,
    repository: Arc<Mutex<Option<&'static str>>>,
    repository_requests: Arc<AtomicUsize>,
    pub(crate) task_requests: Arc<AtomicUsize>,
    pub(crate) task_body: Arc<Mutex<String>>,
    pub(crate) hold_tasks: Arc<std::sync::atomic::AtomicBool>,
    writes: Arc<AtomicUsize>,
}

impl FakeForgejo {
    pub(crate) fn start(handles: &[&str]) -> Self {
        Self::start_at(REPOSITORY_ROUTE, handles)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "keep the fixture's HTTP routes and their request counters together"
    )]
    pub(crate) fn start_at(route: &'static str, handles: &[&str]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let fake = Self {
            url,
            handles: Arc::new(Mutex::new(
                handles.iter().map(|h| (*h).to_owned()).collect(),
            )),
            fail: Arc::default(),
            requests: Arc::default(),
            repository: Arc::default(),
            repository_requests: Arc::default(),
            task_requests: Arc::default(),
            task_body: Arc::new(Mutex::new(
                r#"{"workflow_runs":[{"id":7,"status":"failure"}],"total_count":1}"#.into(),
            )),
            hold_tasks: Arc::default(),
            writes: Arc::default(),
        };
        let writes = Arc::clone(&fake.writes);
        let repository = Arc::clone(&fake.repository);
        let repository_requests = Arc::clone(&fake.repository_requests);
        let (task_requests, task_body, hold_tasks) = (
            fake.task_requests.clone(),
            fake.task_body.clone(),
            fake.hold_tasks.clone(),
        );
        let (list, fail, count) = (
            Arc::clone(&fake.handles),
            Arc::clone(&fake.fail),
            Arc::clone(&fake.requests),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = [0; 4096];
                let read = stream.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..read]).to_lowercase();
                if !request.starts_with("get ") {
                    writes.fetch_add(1, Ordering::SeqCst);
                }
                if request.starts_with("get /repos/owner/repo/actions/tasks") {
                    assert!(request.contains("authorization: token secret"));
                    task_requests.fetch_add(1, Ordering::SeqCst);
                    let start = Instant::now();
                    while hold_tasks.load(Ordering::SeqCst)
                        && start.elapsed() < Duration::from_millis(900)
                    {
                        wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
                    }
                    let body = task_body.lock().unwrap();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    continue;
                }
                if request.starts_with("get /repositories/") {
                    repository_requests.fetch_add(1, Ordering::SeqCst);
                    let (status, body) = repository.lock().unwrap().map_or_else(
                        || ("404 Not Found", String::new()),
                        |name| {
                            (
                                "200 OK",
                                serde_json::json!({"id":42,"full_name":name}).to_string(),
                            )
                        },
                    );
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                    continue;
                }
                if request.contains("/actions/runs/77 ") {
                    let body = r#"{"id":77,"repository":{"id":42},"index_in_repo":1,"workflow_id":"checks.yml","html_url":"http://unused","commit_sha":"01234567"}"#;
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                    continue;
                }
                assert!(
                    request.starts_with(&format!("get {route} ")),
                    "no labels parameter: Forgejo answers an empty one with no job"
                );
                assert!(request.contains("authorization: token secret"));
                count.fetch_add(1, Ordering::SeqCst);
                let failing = *fail.lock().unwrap();
                let (status, body) = if let Some(code) = failing {
                    (format!("{code} Error"), String::new())
                } else {
                    let run_id = if repository.lock().unwrap().is_some() {
                        77
                    } else {
                        0
                    };
                    let records: Vec<_> = list
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|h| serde_json::json!({"handle": h, "runs_on": runs_on(h), "status": "waiting", "repo_id": 42, "run_id": run_id, "name": if h == "instance-handle" { "gate" } else { "" }}))
                        .collect();
                    ("200 OK".into(), serde_json::to_string(&records).unwrap())
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        fake
    }
}

/// A handle that starts with `wrq-` asks for the `wrq-ci` label, any other for none.
fn runs_on(handle: &str) -> Vec<&'static str> {
    if handle.starts_with("wrq-") {
        vec!["wrq-ci"]
    } else {
        vec![]
    }
}

#[test]
fn forgejo_task_conclusion_selects_the_id_and_bounds_unreadable_results() {
    use wrq_runner::Outcome;
    let dir = root();
    let fake = FakeForgejo::start(&[]);
    let config = host(&fake.url, &token_file(dir.path()), "/cfg")
        .only_forgejo()
        .unwrap()
        .clone();
    let settle = |config| {
        crate::forgejo_conclusion::settle(
            crate::pool_service_tests::ended_attempt(),
            Ok((7, "owner/repo".into())),
            config,
            Duration::ZERO,
        )
        .outcome
    };
    for (body, expected, reads) in [
        (
            r#"{"workflow_runs":[{"id":9,"status":"failure"},{"id":7,"status":"success"}]}"#,
            Some(Outcome::Passed),
            1,
        ),
        (
            r#"{"workflow_runs":[{"id":7,"status":"cancelled"}]}"#,
            Some(Outcome::Cancelled),
            1,
        ),
        (
            r#"{"workflow_runs":[{"id":7,"status":"running"}]}"#,
            None,
            3,
        ),
        (
            r#"{"workflow_runs":[{"id":9,"status":"success"}]}"#,
            None,
            3,
        ),
        (r#"{"wrong_shape":[]}"#, None, 3),
    ] {
        *fake.task_body.lock().unwrap() = body.into();
        let before = fake.task_requests.load(Ordering::SeqCst);
        let outcome = settle(Some(&config));
        assert_eq!(fake.task_requests.load(Ordering::SeqCst) - before, reads);
        if let Some(expected) = expected {
            assert_eq!(outcome, Some(expected));
        } else {
            assert!(
                matches!(outcome, Some(Outcome::Error(reason)) if reason.starts_with("forgejo task 7:"))
            );
        }
    }
    let first_page: Vec<_> = (100..150)
        .map(|id| serde_json::json!({"id":id,"status":"success"}))
        .collect();
    *fake.task_body.lock().unwrap() = serde_json::json!({"workflow_runs":first_page}).to_string();
    assert!(
        matches!(settle(Some(&config)), Some(Outcome::Error(reason)) if reason.contains("task not found"))
    );
    assert!(
        matches!(settle(None), Some(Outcome::Error(reason)) if reason.contains("configuration is unavailable"))
    );
}

#[test]
fn forgejo_missing_conclusion_keeps_runner_interruption_reason() {
    use wrq_runner::Outcome;
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.outcome = Some(Outcome::Error("interrupted by a runner stop".into()));
    let settled = crate::forgejo_conclusion::settle(
        attempt,
        Ok((7, "owner/repo".into())),
        None,
        Duration::ZERO,
    );
    assert!(matches!(settled.outcome, Some(Outcome::Error(reason))
        if reason.contains("interrupted by a runner stop")
            && reason.contains("Forgejo configuration is unavailable")));
}

#[test]
fn forgejo_switch_adopts_the_started_one_job_despite_a_stale_waiting_list() {
    one_job_across_switch(
        "echo 'task 7 repo is owner/repo' >&2; until test -f release; do sleep 0.02; done",
        &wrq_runner::Outcome::Passed,
        None,
    );
}

#[test]
fn forgejo_info_only_no_task_ends_locally_without_contacting_the_run() {
    no_task_across_switch(None);
}

#[test]
fn forgejo_switch_recovers_an_old_cleaned_no_task_attempt() {
    no_task_across_switch(Some(true));
}

#[test]
fn forgejo_switch_recovers_an_old_prepared_no_task_attempt() {
    no_task_across_switch(Some(false));
}

fn no_task_across_switch(legacy_cleaned: Option<bool>) {
    one_job_across_switch(
        r#"printf '%s\n' 'level=info msg="single task poller launched"' \
            'level=info msg="single task poller is shutting down"' 'Error: no task received' >&2
exit 2"#,
        &wrq_runner::Outcome::Cancelled,
        legacy_cleaned,
    );
}

fn legacy_no_task_state(runner: &wrq_runner::Runner, id: &str, cleaned: bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    let attempt = loop {
        let attempt = runner.poll(id).unwrap();
        if attempt.cleaned {
            break attempt;
        }
        assert!(Instant::now() < deadline, "attempt {id} was not cleaned");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    };
    let path = runner.directory(id).join("state.json");
    let mut state: serde_json::Value = serde_json::to_value(&attempt).unwrap();
    if state["log"].as_array().is_some_and(Vec::is_empty) {
        state["log"] = serde_json::to_value(runner.logs(id).unwrap()).unwrap();
    }
    state["cleaned"] = cleaned.into();
    state["forgejo_cleanup"]
        .as_object_mut()
        .unwrap()
        .remove("no_task_reported");
    for line in state["log"].as_array_mut().unwrap() {
        let text = line["text"].as_str().unwrap();
        if let Some(suffix) =
            text.strip_prefix("wrq: one-job reported no task received; ending this wrq job only; ")
        {
            line["text"] = format!("wrq: {suffix}").into();
        }
    }
    std::fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
    let attempt_dir = runner.directory(id);
    let dir = attempt_dir.parent().unwrap();
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(dir.join(format!("attempts.sqlite{suffix}")));
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "exercise admission through settlement across one service switch"
)]
fn one_job_across_switch(
    command: &str,
    expected: &wrq_runner::Outcome,
    legacy_cleaned: Option<bool>,
) {
    use crate::service::{advance_startup, tick, PassTiming, Recovery};
    use std::collections::BTreeMap;
    use wrq_runner::{Runner, RunnerConfig};
    let docker = wrq_runner::MockEngine::install();
    let dir = root();
    let image = dir.path().join("image");
    let bin = image.join("usr/local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    private_file(
        &bin.join("forgejo-runner"),
        0o700,
        &format!("#!/bin/sh\n{command}\n"),
    );
    docker.image("runner:1", &image);
    let forge = FakeForgejo::start(&["switch"]);
    *forge.task_body.lock().unwrap() = r#"{"workflow_runs":[{"id":7,"status":"success"}]}"#.into();
    let mut config = host(
        &forge.url,
        &token_file(dir.path()),
        dir.path().to_str().unwrap(),
    );
    let registration = dir.path().join("registration");
    private_file(&registration, 0o600, &runner_json());
    let settings = config.forgejo_mut("forgejo").unwrap();
    settings.registration_file = registration.to_str().unwrap().into();
    let upstream = dir.path().join("engine.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&upstream).unwrap();
    settings.docker_socket = upstream.to_str().unwrap().into();
    let poll = |coordinator: &mut Coordinator<SqliteStore>| {
        let (jobs, complete) = poll_all(config.only_forgejo().unwrap()).unwrap();
        assert!(complete);
        assert!(coordinator
            .place_ci_jobs(&jobs, crate::service::now(), FORGET_AFTER_MS)
            .unwrap()
            .is_none());
    };
    let runner =
        || Arc::new(Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap());
    let id = ci_job_id("switch");
    let live = *expected == wrq_runner::Outcome::Passed;
    let mut container = None;
    {
        let runner = runner();
        let mut old = open(dir.path(), config.clone());
        poll(&mut old);
        let mut tasks = BTreeMap::new();
        tick(&mut old, &runner, &mut tasks, &mut 0, true, 0).unwrap();
        // Switch after the admitted one-job starts, before its start reply reaches the ledger.
        assert_eq!(
            crate::service::join(tasks.remove(&id).unwrap())
                .unwrap()
                .phase,
            Phase::Running
        );
        if live {
            let until = Instant::now() + Duration::from_secs(2);
            loop {
                let attempt = runner.poll(&id).unwrap();
                assert_eq!(attempt.phase, Phase::Running);
                if attempt.forgejo_task() == Some((7, "owner/repo")) {
                    break;
                }
                assert!(Instant::now() < until);
                wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
            }
            container = runner.resources(&id).unwrap().into_iter().next();
            assert!(container.is_some());
            runner.note_runner_stop(&id).unwrap();
        } else if let Some(cleaned) = legacy_cleaned {
            runner.note_runner_stop(&id).unwrap();
            legacy_no_task_state(&runner, &id, cleaned);
        } else {
            runner.note_runner_stop(&id).unwrap();
        }
    }
    let runner = runner();
    let mut new = open(dir.path(), config.clone());
    poll(&mut new); // Forgejo still (incorrectly) lists the same handle as waiting.
    assert_eq!(new.state.jobs.len(), 1);
    assert_eq!(new.state.jobs[&id].phase, Phase::Running);
    new.recovering = Some(1);
    let mut recovery = Recovery {
        checked: Arc::default(),
        docker_calls: Arc::default(),
        reported_calls: 0,
        results: None,
        task: None,
        docker_error: None,
        stop: Arc::default(),
    };
    let mut retry = crate::docker_retry::DockerRetry::default();
    let limit = Instant::now() + Duration::from_secs(4);
    while new.recovering.is_some() {
        advance_startup(
            &mut recovery,
            &mut retry,
            &mut new,
            &runner,
            &mut PassTiming::new(),
        )
        .unwrap();
        assert!(Instant::now() < limit);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
    }
    let mut tasks = BTreeMap::new();
    if let Some(container) = container {
        assert_eq!(new.state.jobs[&id].phase, Phase::Running);
        let adopted = runner.poll(&id).unwrap();
        assert_eq!(adopted.phase, Phase::Running);
        assert_eq!(adopted.forgejo_task(), Some((7, "owner/repo")));
        assert_eq!(runner.resources(&id).unwrap(), [container.as_str()]);
        tick(&mut new, &runner, &mut tasks, &mut 0, true, 0).unwrap();
        assert_eq!(
            docker
                .docker(&["exec", &container, "touch", "/data/release"])
                .code,
            0
        );
    }
    while new.state.jobs[&id].phase != Phase::Ended {
        tick(&mut new, &runner, &mut tasks, &mut 0, true, 0).unwrap();
        assert!(Instant::now() < limit);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
    }
    assert_eq!(new.state.jobs[&id].outcome.as_ref(), Some(expected));
    assert_eq!(
        forge.task_requests.load(Ordering::SeqCst),
        usize::from(live)
    );
    assert_eq!(forge.writes.load(Ordering::SeqCst), 0);
    assert_eq!(new.state.ledger.running(), []);
    assert_eq!(
        docker
            .calls()
            .iter()
            .filter(|call| {
                call.starts_with("compose ") && call.split_whitespace().any(|arg| arg == "start")
            })
            .count(),
        1
    );
    if *expected == wrq_runner::Outcome::Cancelled {
        let attempt = runner.attempt(&id).unwrap();
        assert!(attempt.forgejo_no_task_reported());
        assert!(!attempt.forgejo_claim_refused());
        let warning = if legacy_cleaned.is_some() {
            "Forgejo task may remain claimed"
        } else {
            "ending this wrq job only; Forgejo task may remain claimed"
        };
        assert!(attempt
            .log_lines()
            .iter()
            .any(|line| line.text.contains(warning)));
    }
    assert_eq!(docker.docker(&["volume", "rm", "wrq-tools"]).code, 0);
    assert_eq!(docker.docker(&["image", "rm", "runner:1"]).code, 0);
}

#[test]
fn forgejo_claim_refusal_bypasses_conclusion_and_releases_reservation() {
    let dir = root();
    let fake = FakeForgejo::start(&["refused"]);
    let config = host(&fake.url, &token_file(dir.path()), "/cfg");
    let mut coordinator = open(dir.path(), config);
    coordinator
        .place_ci_jobs(&waiting(&["refused"]), 1, FORGET_AFTER_MS)
        .unwrap();
    let id = ci_job_id("refused");
    coordinator.state.ledger.admit_next().unwrap();
    coordinator.state.jobs.get_mut(&id).unwrap().phase = Phase::Running;
    let mut value = serde_json::to_value(crate::pool_service_tests::ended_attempt()).unwrap();
    value["forgejo_cleanup"] = serde_json::json!({"claim_refused": true,
        "prepared": true, "reported": false, "containers": [], "volumes": []});
    let mut attempt: wrq_runner::Attempt = serde_json::from_value(value).unwrap();
    coordinator
        .receive_observation(&id, Ok(attempt.clone()), false)
        .unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 1);
    attempt.cleaned = true;
    coordinator
        .receive_observation(&id, Ok(attempt), false)
        .unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 0);
    let begin = Instant::now();
    while coordinator.forgejo_ends.contains_key(&id) {
        coordinator.collect_forgejo_ends().unwrap();
        assert!(begin.elapsed() < Duration::from_secs(1));
        std::thread::yield_now();
    }
    assert_eq!(
        coordinator.state.jobs[&id].outcome,
        Some(wrq_runner::Outcome::Cancelled)
    );
    assert_eq!(fake.task_requests.load(Ordering::SeqCst), 0);
}

#[test]
fn forgejo_cleaned_attempt_with_missing_or_mismatched_identity_ends_error_on_replay() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let mut jobs = waiting(&["missing-id", "wrong-repo"]);
    jobs.iter_mut().for_each(|(_, job)| job.repo_id = 42);
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    for (handle, log, reason) in [
        (
            "missing-id",
            serde_json::json!([]),
            "did not log a Forgejo task id",
        ),
        (
            "wrong-repo",
            serde_json::json!([{"sequence":1,"newline":true,"timestamp_ms":0,"service":"job","stream":"Stderr","text":"task 7 repo is other/repo"}]),
            "repository does not match",
        ),
    ] {
        let id = ci_job_id(handle);
        let mut value = serde_json::to_value(crate::pool_service_tests::ended_attempt()).unwrap();
        value["cleaned"] = true.into();
        value["log"] = log;
        let attempt: wrq_runner::Attempt = serde_json::from_value(value).unwrap();
        let source = coordinator
            .state
            .jobs
            .get_mut(&id)
            .unwrap()
            .forgejo
            .as_mut()
            .unwrap();
        source.project = "owner/repo".into();
        source.resolved_repository = true;
        for _ in 0..2 {
            coordinator
                .receive_observation(&id, Ok(attempt.clone()), false)
                .unwrap();
        }
        let begin = Instant::now();
        while coordinator.forgejo_ends.contains_key(&id) {
            coordinator.collect_forgejo_ends().unwrap();
            assert!(begin.elapsed() < Duration::from_secs(1));
            std::thread::yield_now();
        }
        coordinator
            .receive_observation(&id, Ok(attempt), false)
            .unwrap();
        assert!(
            matches!(&coordinator.state.jobs[&id].outcome, Some(wrq_runner::Outcome::Error(error)) if error.contains(reason))
        );
    }
}

pub(crate) fn token_file(dir: &Path) -> String {
    let path = dir.join("token");
    std::fs::write(&path, "secret\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn the_instance_scope_polls_the_admin_route_once_and_takes_a_job_of_an_unlisted_repository() {
    let dir = root();
    let fake = FakeForgejo::start_at(INSTANCE_ROUTE, &["h-1"]);
    let mut config = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    let forgejo = config.forgejo_mut("forgejo").unwrap();
    forgejo.scope = ForgejoScope::Instance;
    forgejo.repositories = vec![];
    // The fake answers the admin route only, and asserts that no other path is asked.
    let waiting = poll_all(forgejo).unwrap().0;
    assert_eq!(fake.requests.load(Ordering::SeqCst), 1);
    assert_eq!(waiting.len(), 1);
    assert_eq!(
        (waiting[0].0.as_str(), waiting[0].1.handle.as_str()),
        ("repo-42", "h-1")
    );
    // The job is queued as a CI job whose source is that repository.
    let mut coordinator = open(dir.path(), config);
    assert!(coordinator
        .place_ci_jobs(&waiting, 1, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    let job = &coordinator.state.jobs[&ci_job_id("h-1")];
    assert_eq!(job.source.project, "repo-42");
    assert_eq!(job.ci.as_ref().unwrap().repository, "repo-42");
}

#[test]
fn only_jobs_asking_for_the_job_label_are_taken_in_either_scope() {
    for (route, scope) in [
        (REPOSITORY_ROUTE, ForgejoScope::Repositories),
        (INSTANCE_ROUTE, ForgejoScope::Instance),
    ] {
        let dir = root();
        let fake = FakeForgejo::start_at(route, &["wrq-1", "daemon-1"]);
        let mut config = host(
            &fake.url,
            &token_file(dir.path()),
            &dir.path().join("cfg").to_string_lossy(),
        );
        let forgejo = config.forgejo_mut("forgejo").unwrap();
        if scope == ForgejoScope::Instance {
            forgejo.scope = scope;
            forgejo.repositories = vec![];
        }
        assert_eq!(poll_all(forgejo).unwrap().0.len(), 2, "no label: every job");
        forgejo.job_label = Some("wrq-ci".into());
        let taken = poll_all(forgejo).unwrap().0;
        assert_eq!(taken.len(), 2, "the poll keeps all labels for cancellation");
        let mut coordinator = open(dir.path(), config.clone());
        coordinator
            .place_ci_jobs(&taken, 1, FORGET_AFTER_MS)
            .unwrap();
        assert!(coordinator.state.jobs.contains_key(&ci_job_id("wrq-1")));
        assert!(!coordinator.state.jobs.contains_key(&ci_job_id("daemon-1")));
        let mut changed = taken.clone();
        changed[0].1.labels.clear();
        coordinator
            .place_ci_jobs(&changed, 2, FORGET_AFTER_MS)
            .unwrap();
        assert_eq!(
            coordinator.state.jobs[&ci_job_id("wrq-1")].phase,
            Phase::Queued
        );
    }
}

#[test]
fn the_repositories_scope_polls_each_listed_repository_as_before() {
    let dir = root();
    let fake = FakeForgejo::start(&["h-1"]);
    let config = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    let waiting = poll_all(config.only_forgejo().unwrap()).unwrap().0;
    assert_eq!(fake.requests.load(Ordering::SeqCst), 1);
    assert_eq!(waiting[0].0, "owner/repo");
}

#[test]
fn the_poller_places_new_handles_at_its_interval_and_survives_an_api_error() {
    let dir = root();
    let fake = FakeForgejo::start(&["h-1", "h-2"]);
    let config = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    let mut coordinator = open(dir.path(), config);
    let mut poller = CiPoller::default();
    // Within the interval of the first request no second one is made, however often it steps.
    let started = Instant::now();
    while coordinator.state.jobs.len() < 2 {
        assert!(started.elapsed() < Duration::from_secs(30));
        poller.step(&mut coordinator, 500);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    wrq_runner::clock::sleep_blocking(Duration::from_millis(200));
    poller.step(&mut coordinator, 900);
    wrq_runner::clock::sleep_blocking(Duration::from_millis(200));
    assert_eq!(fake.requests.load(Ordering::SeqCst), 1);
    let mut clock = 1500;
    let mut run_until = |coordinator: &mut Coordinator<SqliteStore>,
                         done: &dyn Fn(&Coordinator<SqliteStore>) -> bool| {
        let started = Instant::now();
        while !done(coordinator) {
            assert!(started.elapsed() < Duration::from_secs(30));
            clock += 1000;
            poller.step(coordinator, clock);
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
    };
    *fake.fail.lock().unwrap() = Some(500);
    let before = fake.requests.load(Ordering::SeqCst);
    run_until(&mut coordinator, &|_| {
        fake.requests.load(Ordering::SeqCst) >= before + 3
    });
    fake.handles.lock().unwrap().push("h-3".into());
    *fake.fail.lock().unwrap() = None;
    run_until(&mut coordinator, &|c| c.state.jobs.len() == 3);
    assert_eq!(coordinator.state.ledger.waiting_ids().len(), 3);
    poller.finish();
}

#[test]
fn named_pollers_retires_removed_forge_and_finishes() {
    use crate::forge_adapter::ForgePolling;
    use crate::forgejo_ci::NamedPollers;

    let dir = root();
    let fake = FakeForgejo::start(&[]);
    let config = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    let mut coordinator = open(dir.path(), config);
    let mut pollers = NamedPollers::default();
    pollers.step(&mut coordinator, 100);
    let path = dir.path().join("host.toml");
    coordinator.config_path = Some(path.clone());
    std::fs::write(&path, HOST).unwrap();
    coordinator.reload_config().unwrap();
    pollers.step(&mut coordinator, 200);
    assert!(coordinator.forgejo_status.is_none());
    Box::new(pollers).finish();
}
