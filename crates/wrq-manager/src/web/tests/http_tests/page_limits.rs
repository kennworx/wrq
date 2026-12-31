// r[verify api.job-order]
#[test]
fn page_jobs_pagination_covers_large_snapshot() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        // Three ended jobs beyond the first page exercise two continuation pages.
        for n in 0..103 {
            let mut job = template.clone();
            job.id = format!("ended-{n:05}");
            job.phase = wrq_runner::Phase::Ended;
            job.ended_ms = Some(n);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
        let mut active = template;
        active.id = "active".into();
        coordinator.state.jobs.insert(active.id.clone(), active);
    });
    let (status, all) = fixture.get("/api/v1/jobs?all=1");
    assert_eq!(status, 200);
    assert_eq!(all.as_array().unwrap().len(), 105);
    let mut expected = vec!["active".into(), "job-1".into()];
    expected.extend((0..103).rev().map(|n| format!("ended-{n:05}")));
    let mut ids = Vec::new();
    let mut path = "/api/v1/jobs".to_owned();
    for (size, expected_cursor) in [
        (102, Some("ended-00003")),
        (2, Some("ended-00001")),
        (1, None),
    ] {
        let (status, headers, bytes) = fixture.raw("GET", &path);
        assert_eq!(status, 200);
        assert!(bytes.len() < 200_000, "{} bytes", bytes.len());
        let page: Vec<serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(page.len(), size);
        ids.extend(
            page.iter()
                .map(|job| job["id"].as_str().unwrap().to_owned()),
        );
        let next = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("X-Wrq-Next-Before"))
            .map(|(_, cursor)| cursor.as_str());
        assert_eq!(next, expected_cursor);
        if let Some(cursor) = next {
            path = format!("/api/v1/jobs?limit=2&before={cursor}");
        }
    }
    assert_eq!(ids, expected);
}

// r[verify api.page-limit]
#[test]
fn page_jobs_cuts_at_encoded_size() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut template = coordinator.state.jobs["job-1"].clone();
        template.source.project = "p".repeat(512);
        template.source.worktree = "w".repeat(512);
        for n in 0..250 {
            let mut job = template.clone();
            job.id = format!("ended-{n:03}");
            job.phase = wrq_runner::Phase::Ended;
            job.ended_ms = Some(n);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let (status, headers, bytes) = fixture.raw("GET", "/api/v1/jobs?limit=200&before=ended-249");
    assert_eq!(status, 200);
    assert!(bytes.len() < 200_000);
    let page: Vec<serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
    assert!(page.len() < 200);
    let next = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("X-Wrq-Next-Before"))
        .unwrap();
    assert_eq!(page.last().unwrap()["id"], next.1);
}

// r[verify api.row-truncation]
#[test]
fn page_jobs_truncates_oversized_display_strings() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.source.project = "é".repeat(150_000);
        job.cpu_ids = (0..100_000).collect();
    });
    let (status, _, bytes) = fixture.raw("GET", "/api/v1/jobs?limit=200");
    assert_eq!(status, 200);
    assert!(bytes.len() < 4096, "{} bytes", bytes.len());
    let jobs: Vec<serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(jobs[0]["id"], "job-1");
    let typed: wrq_api::types::PageJobsRow = serde_json::from_value(jobs[0].clone()).unwrap();
    assert!(matches!(
        typed,
        wrq_api::types::PageJobsRow::PageJobRecord(_)
    ));
    assert_eq!(jobs[0]["truncated"], true);
    assert_eq!(jobs[0]["cpu_ids"].as_array().unwrap().len(), 64);
    let project = jobs[0]["source"]["project"].as_str().unwrap();
    assert!(project.len() <= 512);
    assert!(project.ends_with('…'));
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(detail["source"]["project"].as_str().unwrap().len(), 300_000);
    assert_eq!(detail["cpu_ids"].as_array().unwrap().len(), 100_000);
}

// r[verify api.page-input]
#[test]
fn page_jobs_checks_cursors_and_limits() {
    let fixture = Fixture::new();
    let request = wrq_api::client::wrq::jobs::request(
        "http://localhost",
        &wrq_api::client::wrq::jobs::Request {
            project: None,
            worktree: None,
            kind: None,
            outcome: None,
            limit: Some("2".into()),
            before: Some("job-1".into()),
            all: Some("1".into()),
        },
    )
    .unwrap();
    assert_eq!(
        request.uri().path_and_query().unwrap().as_str(),
        "/api/v1/jobs?limit=2&before=job-1&all=1"
    );
    for path in [
        "/api/v1/jobs?limit=0",
        "/api/v1/jobs?limit=bad",
        "/api/v1/jobs?limit=2&before=missing",
    ] {
        assert_eq!(fixture.raw("GET", path).0, 400, "{path}");
    }
    let (status, headers, bytes) = fixture.raw("GET", "/api/v1/jobs?limit=2&before=job-1");
    assert_eq!(status, 200);
    assert_eq!(bytes, b"[]");
    assert!(!headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("X-Wrq-Next-Before")));
    assert_eq!(fixture.raw("GET", "/api/v1/jobs?before=job-1").2, b"[]");
    assert_eq!(fixture.raw("GET", "/api/v1/jobs?before=missing").0, 400);
}

// r[verify api.row-truncation]
#[test]
fn page_jobs_truncates_nested_maps_and_arrays() {
    let map = (0..100)
        .map(|n| (format!("key-{n:03}"), serde_json::json!(["x".repeat(600)])))
        .collect();
    let mut value = serde_json::Value::Object(map);
    assert!(crate::http::truncate_page_text(&mut value));
    let object = value.as_object().unwrap();
    assert_eq!(object.len(), 64);
    assert_eq!(object["key-000"][0].as_str().unwrap().len(), 512);
    let mut unchanged = serde_json::json!({"a": ["short"]});
    assert!(!crate::http::truncate_page_text(&mut unchanged));
}

// r[verify api.row-truncation]
#[test]
fn page_jobs_keeps_normal_display_strings() {
    let fixture = Fixture::new();
    fixture.set_page_now(10_000);
    let (status, legacy) = fixture.get("/api/v1/jobs?all=1");
    assert_eq!(status, 200);
    fixture.set_page_now(11_000);
    let (status, mut paged) = fixture.get("/api/v1/jobs?limit=200");
    assert_eq!(status, 200);
    let mut expected = legacy[0].clone();
    expected.as_object_mut().unwrap().remove("platforms");
    expected.as_object_mut().unwrap().remove("cache_id");
    // The fixture job was submitted at 1,000 ms. Check each age at its own
    // fetch time, then compare the rest of the row, including display strings.
    for (row, age) in [(&mut expected, 9), (&mut paged[0], 10)] {
        let actual = row.as_object_mut().unwrap().remove("queued_s_ago");
        assert_eq!(actual, Some(serde_json::json!(age)));
    }
    assert_eq!(paged[0], expected);
}

#[test]
fn client_ls_publishes_known_written_bytes() {
    for expected in [Some(1_610_612_736), Some(0), None] {
        let fixture = Fixture::with_state(|coordinator| {
            let job = coordinator.state.jobs.get_mut("job-1").unwrap();
            job.phase = wrq_runner::Phase::Ended;
            job.written_bytes = expected;
        });
        let (status, _, bytes) = fixture.raw("GET", "/api/v1/jobs?limit=200");
        assert_eq!(status, 200);
        let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let row = page
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "job-1")
            .unwrap();
        assert_eq!(
            row.get("written_bytes").and_then(serde_json::Value::as_u64),
            expected
        );
        let (status, _, bytes) = fixture.raw("GET", "/api/v1/client/ls?limit=200");
        assert_eq!(status, 200);
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let row = value["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "job-1")
            .unwrap();
        assert_eq!(
            row.get("written_bytes").and_then(serde_json::Value::as_u64),
            expected
        );
    }
}

#[test]
fn running_writes_reach_client_summary_and_web_view() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(0).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0, "usage":{"cpu_millis":0, "peak_cpu_millis":0, "memory":0, "peak_memory":0, "written_bytes":104_857_600}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
    });
    let (status, _, bytes) = fixture.raw("GET", "/api/v1/jobs?limit=200");
    assert_eq!(status, 200);
    let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(page[0]["written_bytes"], 104_857_600);
    let (status, _, bytes) = fixture.raw("GET", "/api/v1/client/ls?limit=200");
    assert_eq!(status, 200);
    let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(page["jobs"][0]["attempt"]["written_bytes"], 104_857_600);
}

#[test]
fn scratch_directory_reaches_client_status_contract() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "scratch_dir":"/srv/ci/scratch/instance/project/job", "started_at":wrq_core::UnixMillis::from_millis(0).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0, "usage":{"cpu_millis":0, "peak_cpu_millis":0, "memory":0, "peak_memory":0}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
    });
    for route in ["/api/v1/client/status", "/api/v1/client/ls"] {
        let (status, value) = fixture.get(route);
        assert_eq!(status, 200);
        assert_eq!(
            value["jobs"][0]["attempt"]["scratch_dir"],
            "/srv/ci/scratch/instance/project/job"
        );
        let _: wrq_api::types::ClientLs = serde_json::from_value(value).unwrap();
    }
}

#[test]
fn image_build_warning_reaches_client_job_summaries() {
    let warning = "wrq: warning: alias belongs to another repository";
    let fixture = Fixture::with_state(|coordinator| {
        coordinator
            .state
            .jobs
            .get_mut("job-1")
            .unwrap()
            .image_build_warning = Some(warning.into());
    });
    for route in ["/api/v1/client/ls", "/api/v1/client/ls?id=job-1"] {
        let (status, value) = fixture.get(route);
        assert_eq!(status, 200);
        let reply: wrq_api::types::ClientLs = serde_json::from_value(value).unwrap();
        assert_eq!(
            reply.jobs[0].image_build_warning.as_deref(),
            Some(warning),
            "{route}"
        );
    }
}

#[test]
fn client_ls_limits_encoded_size() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut template = coordinator.state.jobs["job-1"].clone();
        template.name = "large-model-name".repeat(1000);
        for n in 0..150 {
            let mut job = template.clone();
            job.id = format!("ended-{n:03}");
            job.phase = wrq_runner::Phase::Ended;
            job.ended_ms = Some(n);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let (status, _, bytes) = fixture.raw("GET", "/api/v1/client/ls?limit=200");
    assert_eq!(status, 200);
    assert!(bytes.len() < 900 * 1024);
    let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(page["next"].is_string());
    assert!(page["jobs"].as_array().unwrap().len() < 101);
}
