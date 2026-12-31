use wrq_core::UnixMillis;

#[test]
fn ls_shows_the_lines_of_the_current_attempt_for_a_multi_attempt_job() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(1);
    value["attempt_lines"] = serde_json::json!(42);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20}
    ]);
    let job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(&[job], false, &mut out).unwrap();
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("attempt 2, running 20s (total 30s), 42 lines"));
}

#[test]
fn ls_shows_no_line_count_for_a_single_attempt_job() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempt_lines"] = serde_json::json!(42);
    let job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(&[job], false, &mut out).unwrap();
    assert!(!String::from_utf8(out).unwrap().contains("lines"));
}

#[test]
fn an_old_coordinator_without_attempt_lines_shows_the_listing_as_before() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(1);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20}
    ]);
    let job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(&[job], false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Ended test /a written unknown - attempt 2, running 20s (total 30s)\n"
    );
}

#[test]
fn a_job_with_three_attempts_shows_attempt_running_and_total() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(2);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20},
        {"attempt":2,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":30}
    ]);
    let job = serde_json::from_value(value).unwrap();
    for full in [false, true] {
        let mut out = Vec::new();
        write_jobs_detail(std::slice::from_ref(&job), false, full, &mut out).unwrap();
        assert!(String::from_utf8(out)
            .unwrap()
            .contains("attempt 3, running 30s (total 1m00s)"));
    }
}

#[test]
fn a_running_attempt_adds_only_its_own_elapsed_time() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(2);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20}
    ]);
    value["attempt"] = serde_json::json!({
        "host":"host", "started_at":wrq_core::UnixMillis::from_millis(100_000).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0,
        "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0,"container_count":null},
        "last_output_at":null, "steps":[], "diagnostics":[]
    });
    let job = serde_json::from_value(value).unwrap();
    assert_eq!(
        attempt_timing(&job, UnixMillis::from_millis(130_999)).unwrap(),
        "attempt 3, running 30s (total 1m00s)"
    );
    assert_eq!(
        attempt_timing(&job, UnixMillis::from_millis(99_999)).unwrap(),
        "attempt 3, running 0s (total 30s)"
    );
}

#[test]
fn resumed_legacy_job_marks_incomplete_total_unknown() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(2);
    value["attempts"] = serde_json::json!([
        {"attempt":2,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":30}
    ]);
    let job = serde_json::from_value(value).unwrap();
    assert_eq!(
        attempt_timing(&job, UnixMillis::from_millis(130_000)).unwrap(),
        "attempt 3, running 30s (total unknown)"
    );
}

#[test]
fn queued_resume_shows_new_attempt_without_counting_wait() {
    let mut value = serde_json::to_value(job_with("Queued", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(2);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20}
    ]);
    let job = serde_json::from_value(value).unwrap();
    assert_eq!(
        attempt_timing(&job, UnixMillis::from_millis(130_000)).unwrap(),
        "attempt 3, running 0s (total 30s)"
    );
}

#[test]
fn a_job_with_one_attempt_shows_no_attempt_text() {
    let job = job_with("Running", &serde_json::Value::Null);
    let mut out = Vec::new();
    write_jobs_detail(&[job], false, true, &mut out).unwrap();
    assert!(!String::from_utf8(out).unwrap().contains("attempt"));
}

#[test]
fn the_wait_between_attempts_is_not_running_time() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(1);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10,"started_at":wrq_core::UnixMillis::from_millis(0).to_utc_text().unwrap(),"ended_at":wrq_core::UnixMillis::from_millis(10000).to_utc_text().unwrap(),"waited_s":100},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20,"started_at":wrq_core::UnixMillis::from_millis(110_000).to_utc_text().unwrap(),"ended_at":wrq_core::UnixMillis::from_millis(130_000).to_utc_text().unwrap()}
    ]);
    let job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs_detail(&[job], false, true, &mut out).unwrap();
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("attempt 2, running 20s (total 30s)"));
}

#[test]
fn an_old_attempt_row_without_times_shows_no_waited_line() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20}
    ]);
    let job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_attempt_waits(&job, &mut out).unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), "");
}

#[test]
fn status_with_a_job_id_shows_only_that_job_with_its_waited_lines() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(2);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10,"ended_at":wrq_core::UnixMillis::from_millis(10000).to_utc_text().unwrap()},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20,"started_at":wrq_core::UnixMillis::from_millis(70000).to_utc_text().unwrap(),"ended_at":wrq_core::UnixMillis::from_millis(90000).to_utc_text().unwrap()},
        {"attempt":2,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":30,"started_at":wrq_core::UnixMillis::from_millis(100_000).to_utc_text().unwrap()}
    ]);
    let job: wrq_manager::Job = serde_json::from_value(value).unwrap();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let _config = http_config(&format!("http://{}", server.server_addr()));
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert!(request.url().contains("id=abc"));
        let mut other = job.clone();
        other.id = "other".into();
        let response = wrq_manager::Response {
            version: wrq_core::PROTOCOL_VERSION,
            jobs: vec![job, other],
            ..Default::default()
        };
        request
            .respond(wrq_runner::test_http::Response::from_string(
                serde_json::to_string(&response).unwrap(),
            ))
            .unwrap();
    });
    let command = crate::cli::Command::Status(crate::cli::StatusArgs {
        id: Some("abc".into()),
        scope: crate::cli::Scope {
            all: true,
            json: false,
        },
        runner: false,
    });
    let mut out = Vec::new();
    crate::client::execute_with_stop(
        &command,
        &mut out,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    thread.join().unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("abc model"));
    assert!(!text.contains("other model"));
    assert!(text.ends_with("  waited 1m00s\n  waited 10s\n"));
}

#[test]
fn attempt_waits_cover_missing_gaps_and_a_live_successor() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(4);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10,"ended_at":wrq_core::UnixMillis::from_millis(10000).to_utc_text().unwrap()},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10,"started_at":wrq_core::UnixMillis::from_millis(20000).to_utc_text().unwrap(),"ended_at":wrq_core::UnixMillis::from_millis(30000).to_utc_text().unwrap()},
        {"attempt":2,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10,"ended_at":wrq_core::UnixMillis::from_millis(50000).to_utc_text().unwrap()},
        {"attempt":3,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10,"started_at":wrq_core::UnixMillis::from_millis(40000).to_utc_text().unwrap(),"ended_at":wrq_core::UnixMillis::from_millis(60000).to_utc_text().unwrap()}
    ]);
    value["attempt"] = serde_json::json!({
        "host":"host", "started_at":wrq_core::UnixMillis::from_millis(80000).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0,
        "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0,"container_count":null},
        "last_output_at":null, "steps":[], "diagnostics":[]
    });
    let mut job: wrq_manager::Job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_attempt_waits(&job, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "  waited 10s\n  waited 20s\n"
    );

    job.attempt.as_mut().unwrap().started_ms = 60_000;
    let mut out = Vec::new();
    write_attempt_waits(&job, &mut out).unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), "  waited 10s\n  waited 0s\n");

    job.attempt_number = 3;
    let mut out = Vec::new();
    write_attempt_waits(&job, &mut out).unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), "  waited 10s\n");
    job.attempt_number = 4;
    job.attempts.last_mut().unwrap().ended_at = None;
    job.attempts[1].attempt = 7;
    let mut out = Vec::new();
    write_attempt_waits(&job, &mut out).unwrap();
    assert_eq!(out, Vec::<u8>::new());
    job.attempts.truncate(1);
    job.attempt_number = 0;
    let mut out = Vec::new();
    write_attempt_waits(&job, &mut out).unwrap();
    assert_eq!(out, Vec::<u8>::new());
}
