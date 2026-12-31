fn fixture(events: &Value) -> Fixture {
    Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(
            serde_json::from_value(json!({
                "host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(1000).to_utc_text().unwrap(), "ended_at":null, "memory_limit":134_217_728,
                "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
                "last_output_at":"1970-01-01T00:00:01.000Z","steps":events,"diagnostics":[]
            }))
            .unwrap(),
        );
    })
}

fn write_log(fixture: &Fixture, records: &Value) {
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = "job-1".into();
    attempt.phase = wrq_runner::Phase::Running;
    let lines: Vec<wrq_runner::LogLine> = serde_json::from_value(records.clone()).unwrap();
    wrq_runner::save_attempt_with_logs_to_db(
        &fixture.root.path().join("attempts"),
        &attempt,
        &lines,
    )
    .unwrap();
}

// r[verify api.step-links]
#[test]
fn http_step_links_match_exact_retained_start_markers() {
    let fixture = fixture(&json!([
        {"timestamp":"1970-01-01T00:00:01.000Z","depth":1,"name":"compile","status":"started"},
        {"timestamp":"1970-01-01T00:00:01.000Z","depth":2,"name":"compile","status":"started"},
        {"timestamp":"1970-01-01T00:00:01.000Z","depth":3,"name":"omitted","status":"started"},
        {"timestamp":"1970-01-01T00:00:01.000Z","depth":3,"name":"omitted","status":"passed in 2s"},
        {"timestamp":"1970-01-01T00:00:01.000Z","depth":4,"name":"omitted","status":"started"}
    ]));
    let records: Vec<_> = ["ordinary compile output", "[step 1 compile: started]", "[step 02 compile: started]", "[step 3 omitted: passed in 2s]", "[step 4 omitted: started]"]
        .into_iter().enumerate().map(|(index,text)| json!({"sequence":index+1,"timestamp":"1970-01-01T00:00:01.000Z","stream":"Stdout","text":text,"service":"job","newline":true})).collect();
    write_log(&fixture, &json!(records));
    let (status, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    let steps = detail["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[0]["line"], 1);
    assert_eq!(steps[1]["line"], 2);
    assert!(steps[2]["line"].is_null());
    assert_eq!(steps[3]["line"], 4);
}

#[test]
fn http_steps_pair_cross_stream_events_chronologically() {
    let fixture = fixture(&json!([
        {"timestamp":"1970-01-01T00:00:03.000Z","depth":1,"name":"compile","status":"passed in 2s"},
        {"timestamp":"1970-01-01T00:00:04.000Z","depth":2,"name":"tests","status":"failed (exit 23) in 2s"},
        {"timestamp":"1970-01-01T00:00:05.000Z","depth":1,"name":"orphan pass","status":"passed in 1s"},
        {"timestamp":"1970-01-01T00:00:06.000Z","depth":1,"name":"orphan fail","status":"failed (exit 1) in 1s"},
        {"timestamp":"1970-01-01T00:00:07.000Z","depth":1,"name":"instant","status":"passed in 0s"},
        {"timestamp":"1970-01-01T00:00:02.000Z","depth":2,"name":"tests","status":"started"},
        {"timestamp":"1970-01-01T00:00:01.000Z","depth":1,"name":"compile","status":"started"},
        {"timestamp":"1970-01-01T00:00:07.000Z","depth":1,"name":"instant","status":"started"}
    ]));
    let records: Vec<_> = [
        (1000,"Stderr","[step 1 compile: started]"),
        (2000,"Stderr","[step 2 tests: started]"),
        (3000,"Stdout","[step 1 compile: passed in 2s]"),
        (4000,"Stdout","[step 2 tests: failed (exit 23) in 2s]"),
        (5000,"Stdout","[step 1 orphan pass: passed in 1s]"),
        (6000,"Stdout","[step 1 orphan fail: failed (exit 1) in 1s]"),
        (7000,"Stderr","[step 1 instant: started]"),
        (7000,"Stdout","[step 1 instant: passed in 0s]")
    ].into_iter().enumerate().map(|(index,(timestamp_ms,stream,text))| json!({"sequence":index+1,"timestamp":wrq_core::UnixMillis::from_millis(timestamp_ms).to_utc_text().unwrap(),"stream":stream,"text":text,"service":"job","newline":true})).collect();
    write_log(&fixture, &json!(records));
    let (status, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    let steps: Vec<_> = detail["steps"].as_array().unwrap().iter().map(|step| json!({
        "name":step["name"],"state":step["state"],"started_s":step["started_s"],"duration_s":step["duration_s"],"line":step["line"]
    })).collect();
    assert_eq!(
        json!(steps),
        json!([
            {"name":"compile","state":"passed","started_s":0,"duration_s":2,"line":0},
            {"name":"tests","state":"failed","started_s":1,"duration_s":2,"line":1},
            {"name":"orphan pass","state":"passed","started_s":4,"duration_s":null,"line":null},
            {"name":"orphan fail","state":"failed","started_s":5,"duration_s":null,"line":null},
            {"name":"instant","state":"passed","started_s":6,"duration_s":0,"line":6}
        ])
    );
}

#[test]
fn http_tla_records_and_kind_filters_share_the_fixture_store() {
    let fixture = Fixture::with_state(|coordinator| {
        let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3,4,5,6,7]\ngeneral=[8]\n[memory]\ntotal='128GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
        coordinator.state.ledger.reload(config);
        let mut request = crate::Request::new("submit");
        let mut submission = crate::manager_tests::tla_submission();
        submission.tla.as_mut().unwrap().size = Some(wrq_core::Size::Medium);
        request.submission = Some(submission);
        coordinator.handle(&request, 2000).unwrap();
    });
    let (status, jobs) = fixture.get("/api/v1/jobs");
    assert_eq!(status, 200);
    assert_eq!(jobs.as_array().unwrap().len(), 2);
    let id = crate::manager_tests::tla_submission().id;
    let (status, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(status, 200);
    assert_eq!(detail["kind"], "tla");
    assert_eq!(detail["spec"], "Spec");
    assert_eq!(detail["size"], "medium");
    assert_eq!(detail["cache_id"], id);
    assert_eq!(detail["cpus"], 8);
    assert_eq!(detail["mem_gib"], 45.0);
    assert_eq!(detail["priority"], 50);
    assert_eq!(
        fixture
            .get("/api/v1/jobs?kind=tla")
            .1
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        fixture.get("/api/v1/jobs?kind=container").1[0]["id"],
        "job-1"
    );
    assert_eq!(fixture.get("/api/v1/jobs?kind=quint").1, json!([]));
    let (_, hosts) = fixture.get("/api/v1/hosts");
    let waiting = hosts[0]["waiting"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == id)
        .unwrap();
    assert_eq!(waiting["waiting_for"], "admission");
}
