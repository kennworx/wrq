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
        "saves=0 bytes=na state_row_bytes=0 by=none"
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
        "saves=0 bytes=na state_row_bytes=0 by=none"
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
        .place_ci_jobs(&[], last_seen - 1, FORGET_AFTER_MS)
        .unwrap();
    assert!(coordinator.state.ci_handles.contains_key("h"));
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
        "CREATE TRIGGER refuse BEFORE INSERT ON ledger_state BEGIN SELECT RAISE(ABORT, 'refused'); END;",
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
        r#"time="2026-11-23T13:02:29Z" level=info msg="task 4677 repo is team/demo https://data.forgejo.org https://git.example.test""#,
    ];
    let attempt = |lines: Vec<&str>| {
        let mut value = serde_json::to_value(crate::pool_service_tests::ended_attempt()).unwrap();
        value["log"] = lines.iter().enumerate().map(|(i, text)| serde_json::json!({ "sequence": i + 1, "newline": true, "timestamp": "1970-01-01T00:00:00.000Z", "service": "job", "stream": "Stdout", "text": text })).collect();
        serde_json::from_value(value).unwrap()
    };
    let real = coordinator.state.jobs.get_mut(&ci_job_id("real")).unwrap();
    crate::forgejo_ci::observe_log_project(real, &attempt(preamble[..5].to_vec()));
    assert_eq!(real.forgejo.as_ref().unwrap().project, "repo-2");
    crate::forgejo_ci::observe_log_project(real, &attempt(preamble.to_vec()));
    assert_eq!(real.forgejo.as_ref().unwrap().project, "team/demo");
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
    let observe = |coordinator: &mut Manager<SqliteStore>, handle: &str, line: &str| {
        let mut value = serde_json::to_value(crate::pool_service_tests::ended_attempt()).unwrap();
        value["phase"] = serde_json::json!("Running");
        value["log"] = serde_json::json!([{ "sequence": 1, "newline": true, "timestamp": "1970-01-01T00:00:00.000Z", "service": "job", "stream": "Stdout", "text": line }]);
        coordinator
            .observed(
                &ci_job_id(handle),
                Ok(serde_json::from_value(value).unwrap()),
                false,
            )
            .unwrap();
    };
    let project = |coordinator: &Manager<SqliteStore>, handle: &str| {
        coordinator.state.jobs[&ci_job_id(handle)]
            .forgejo
            .as_ref()
            .unwrap()
            .project
            .clone()
    };
    assert_eq!(project(&coordinator, "log"), "repo-2");
    observe(&mut coordinator, "log", "task 7 repo is team/demo");
    assert_eq!(project(&coordinator, "log"), "team/demo");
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
    observe(&mut coordinator, "log", "task 7 repo is team/demo");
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
    value["log"] = serde_json::json!([{ "sequence": 1, "newline": false, "timestamp": "1970-01-01T00:00:00.000Z", "service": "job", "stream": "Stdout", "text": "task 7 repo is owner/name" }]);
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
        value["log"] = serde_json::json!([{ "sequence": 1, "newline": true, "timestamp": "1970-01-01T00:00:00.000Z", "service": "job", "stream": "Stdout", "text": line }]);
        crate::forgejo_ci::observe_log_project(job, &serde_json::from_value(value).unwrap());
        assert_eq!(job.forgejo.as_ref().unwrap().project, "repo-2", "{line}");
        assert!(!job.forgejo_log_checked);
    }
}
