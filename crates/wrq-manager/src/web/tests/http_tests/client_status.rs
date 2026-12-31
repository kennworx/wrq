#[test]
fn generated_versions_route_matches_exec_inventory() {
    let fixture = Fixture::new();
    let dir = fixture.root.path().join("versions/1.0.0");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("manifest.toml"),
        format!(
            "version='1.0.0'\nprotocol={}\nledger_schema=1\n",
            wrq_core::PROTOCOL_VERSION
        ),
    )
    .unwrap();
    std::fs::write(dir.join("bad"), "1.0.0\nconfig refused\n").unwrap();
    let (status, value) = fixture.get("/api/v1/client/versions");
    assert_eq!(status, 200);
    let exec = serde_json::to_value(fixture.call(Request::new("versions")).unwrap()).unwrap();
    assert_eq!(value["runner_versions"], exec["runner_versions"]);
    assert_eq!(value["runner_version"], exec["runner_version"]);
    assert_eq!(
        value["runner_versions"][0]["bad"],
        "config refused (recorded when newest 1.0.0; a newer candidate permits retry)"
    );
}

#[test]
fn ended_job_read_does_not_query_run_history_totals() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Ended;
        rusqlite::Connection::open(coordinator.root.join("state.sqlite"))
            .unwrap()
            .execute_batch("DROP TABLE run_series")
            .unwrap();
    });
    let (status, body) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["state"], "ended");
    assert_eq!(fixture.get("/api/v1/config").0, 500);
}

#[test]
fn generated_status_and_ls_match_exec() {
    let fixture =
        Fixture::with_state(|coordinator| coordinator.local_host = Some("fixture".into()));
    for (verb, query, worktree, id) in [
        ("status", "", None, None),
        ("status", "?worktree=%2Fmissing", Some("/missing"), None),
        ("ls", "?id=job-1", None, Some("job-1")),
    ] {
        let mut request = Request::new(verb);
        request.worktree = worktree.map(str::to_owned);
        request.id = id.map(str::to_owned);
        let mut exec = serde_json::to_value(fixture.call(request).unwrap()).unwrap();
        if verb == "ls" {
            let summary: wrq_api::types::ClientLs = serde_json::from_value(exec).unwrap();
            exec = serde_json::to_value(summary).unwrap();
            for job in exec["jobs"].as_array_mut().unwrap() {
                if job["attempt_number"] == 0 {
                    job.as_object_mut().unwrap().remove("attempt_number");
                    job.as_object_mut().unwrap().remove("attempts");
                }
            }
        }
        let (status, mut value) = fixture.get(&format!("/api/v1/client/{verb}{query}"));
        assert_eq!(status, 200);
        if verb == "ls" {
            assert!(value
                .as_object_mut()
                .unwrap()
                .remove("snapshot_age_ms")
                .unwrap()
                .is_u64());
        }
        if verb == "status" && worktree.is_none() {
            assert_eq!(value["job_counts"]["queued"], 1);
            value.as_object_mut().unwrap().remove("job_counts");
        }
        if verb == "status" {
            for job in value["jobs"].as_array_mut().unwrap() {
                job.as_object_mut().unwrap().remove("waiting");
            }
        }
        assert_eq!(value, exec);
    }
}

#[test]
fn ls_exposes_multiple_attempts_but_not_single_attempt_details() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut single = coordinator.state.jobs["job-1"].clone();
        single.id = "single".into();
        coordinator.state.jobs.insert(single.id.clone(), single);
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.attempt_number = 2;
        job.attempts.push(wrq_runner::AttemptEnd {
            attempt: 0,
            exit_code: Some(0),
            signal: wrq_runner::Signal::None,
            oom_killed: false,
            error: None,
            reason: wrq_runner::EndReason::Exited,
            ran_s: 10,
            started_at: Some(wrq_core::UnixMillis::from_millis(0)),
            ended_at: Some(wrq_core::UnixMillis::from_millis(10_000)),
            waited_s: Some(5),
        });
    });
    let (status, value) = fixture.get("/api/v1/client/ls?id=job-1");
    assert_eq!(status, 200);
    assert_eq!(value["jobs"][0]["attempt_number"], 2);
    assert_eq!(value["jobs"][0]["attempt_lines"], 0);
    assert_eq!(value["jobs"][0]["attempts"][0]["ran_s"], 10);
    let (_, single) = fixture.get("/api/v1/client/ls?id=single");
    assert!(single["jobs"][0].get("attempt_number").is_none());
    assert!(single["jobs"][0].get("attempt_lines").is_none());
    assert!(single["jobs"][0].get("attempts").is_none());
}

#[test]
fn client_ls_keeps_resume_facts_for_a_first_attempt_pause() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Paused;
        job.outcome = Some(wrq_runner::Outcome::Paused("at its 1200s cap".into()));
        job.size = Some(wrq_core::Size::Medium);
        job.attempts = serde_json::from_value(serde_json::json!([
            {"attempt":0,"exit_code":75,"signal":"None","oom_killed":false,"error":null,"reason":"Cap","ran_s":1260}
        ])).unwrap();
    });
    let (status, value) = fixture.get("/api/v1/client/ls?id=job-1");
    assert_eq!(status, 200);
    let job = &value["jobs"][0];
    assert_eq!(job["size"], "Medium");
    assert_eq!(job["attempts"][0]["ran_s"], 1260);
    assert!(job.get("attempt_number").is_none());
}

#[test]
fn client_ls_uses_the_current_attempt_count() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.attempt_number = 1;
        job.attempt_lines = Some(23);
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(0).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
    });
    let (status, value) = fixture.get("/api/v1/client/ls?id=job-1");
    assert_eq!(status, 200);
    assert_eq!(value["jobs"][0]["attempt_lines"], 23);
}

#[test]
fn listing_counts_a_truncated_line_once_after_observation() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator
            .state
            .jobs
            .get_mut("job-1")
            .unwrap()
            .attempt_number = 1;
        let attempt = crate::level_facts_tests::attempt_after("job-1-1", 0, &[]);
        let mut value = serde_json::to_value(attempt).unwrap();
        value["phase"] = serde_json::json!("Running");
        value["log"] = serde_json::json!([{"sequence":2,"newline":true,"timestamp":"1970-01-01T00:00:00.000Z","service":"job","stream":"Stdout","text":"start [wrq: middle of long line omitted] end"}]);
        value["next_log_sequence"] = serde_json::json!(2);
        value["truncated_lines"] = serde_json::json!(1);
        coordinator
            .observed("job-1", Ok(serde_json::from_value(value).unwrap()), false)
            .unwrap();
    });
    let (status, value) = fixture.get("/api/v1/client/ls?id=job-1");
    assert_eq!(status, 200);
    assert_eq!(value["jobs"][0]["attempt_lines"], 1);
}

#[test]
fn ls_does_not_scan_the_log_per_request() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.attempt_number = 1;
        job.attempt_lines = Some(23);
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(0).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
    });
    let before = crate::http_logs::OPEN_COUNT.load(Ordering::Relaxed);
    for _ in 0..100 {
        let (status, value) = fixture.get("/api/v1/client/ls?id=job-1");
        assert_eq!(status, 200);
        assert_eq!(value["jobs"][0]["attempt_lines"], 23);
    }
    assert_eq!(crate::http_logs::OPEN_COUNT.load(Ordering::Relaxed), before);
}

#[test]
fn status_with_job_id_looks_up_an_old_ended_job() {
    let fixture = Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        for n in 0..110 {
            let mut job = template.clone();
            job.id = format!("ended-{n:03}");
            job.phase = wrq_runner::Phase::Ended;
            job.ended_ms = Some(n);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let (status, value) = fixture.get("/api/v1/client/status?id=ended-000");
    assert_eq!(status, 200);
    let jobs = value["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["id"], "ended-000");
}

#[test]
fn large_unfiltered_client_errors_have_a_reason() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut template = coordinator.state.jobs["job-1"].clone();
        let mut attempt =
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after("job-1", 0, &[]));
        attempt.series = (0..3)
            .map(|n| crate::ResourceSample {
                timestamp_ms: n * 1000,
                cpu_millis: 500,
                memory: 64 * 1024 * 1024,
                containers: std::collections::BTreeMap::default(),
            })
            .collect();
        template.attempt = Some(attempt);
        for n in 0..30 {
            template.references.push(crate::JobReference {
                source: template.source.clone(),
                name: format!("model-configuration-{n}-{}", "long-name".repeat(10)),
                submitted_ms: Some(n),
            });
        }
        for n in 0..3_000 {
            let mut job = template.clone();
            job.id = format!("ended-{n:05}");
            job.phase = wrq_runner::Phase::Ended;
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
        let mut active = template;
        active.id = "active".into();
        active.phase = wrq_runner::Phase::Running;
        coordinator.state.jobs.insert(active.id.clone(), active);
    });
    for path in ["/api/v1/client/status", "/api/v1/client/ls"] {
        let (status, _, body) = fixture.raw("GET", path);
        eprintln!("{path}: status={status}, bytes={}", body.len());
        assert_eq!(status, 200, "{path}: {}", String::from_utf8_lossy(&body));
        assert!(body.len() <= 1_048_576, "{path}");
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(body["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["id"] == "active"));
        if path.ends_with("status") {
            assert_eq!(body["job_counts"]["ended"], 3_000);
            assert_eq!(body["job_counts"]["running"], 1);
        }
    }
}

#[test]
fn scoped_status_with_model_series_stays_within_response_limit() {
    let fixture = Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        for n in 0..10 {
            let mut job = template.clone();
            job.id = if n == 4 {
                "job-1".into()
            } else {
                format!("model-{n}")
            };
            job.source.worktree = "/models".into();
            job.job_file = "[jobs.model]\nkind='quint'\nmodel='model.qnt'".into();
            job.tla = Some(wrq_core::TlaInput {
                configuration: "model.qnt".into(),
                size: None,
                identity: "test".into(),
            });
            job.written_bytes = Some(176_000_000_000);
            job.phase = match n.cmp(&4) {
                std::cmp::Ordering::Less => wrq_runner::Phase::Ended,
                std::cmp::Ordering::Equal => wrq_runner::Phase::Running,
                std::cmp::Ordering::Greater => wrq_runner::Phase::Queued,
            };
            if n < 5 {
                let mut attempt = crate::AttemptStatus::from(
                    &crate::level_facts_tests::attempt_after(&job.id, 0, &[]),
                );
                attempt.log_lines = (n < 4).then_some([87, 263, 531, 2231][n.min(3)]);
                if n < 4 {
                    attempt.facts = Some(wrq_runner::ExecFacts {
                        output_truncated: false,
                        exit_status: Some(0),
                        signal: None,
                        elapsed_ms: 100_000,
                        cap_exhausted: false,
                        cap_reason: None,
                        pause_kind: None,
                        simulate_capped: false,
                        tla: wrq_runner::TlaFacts::default(),
                    });
                }
                attempt.level_series = (1..=1000)
                    .map(|depth| crate::level_facts_tests::record("level", depth))
                    .collect();
                job.attempt = Some(attempt);
            }
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
        let mut request = Request::new("status");
        request.worktree = Some("/models".into());
        let response = coordinator.handle(&request, 1).unwrap();
        let job = response
            .jobs
            .iter()
            .find(|job| job.id == "model-3")
            .unwrap();
        let value = serde_json::to_value(job).unwrap();
        eprintln!("field | encoded bytes (job with 2231 log lines)");
        for (key, field) in value.as_object().unwrap() {
            eprintln!("{key} | {}", serde_json::to_vec(field).unwrap().len());
        }
        for (key, field) in value["attempt"].as_object().unwrap() {
            eprintln!(
                "attempt.{key} | {}",
                serde_json::to_vec(field).unwrap().len()
            );
        }
    });
    log(&fixture, &[(1, "Stdout", "model output", true)], false);
    let (status, _, body) = fixture.raw("GET", "/api/v1/client/status?worktree=%2Fmodels");
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert!(body.len() <= 1_048_576);
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["truncated"], true);
    assert!(body["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|job| job["id"] == "job-1"));
    let model = body["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == "model-3")
        .unwrap();
    assert_eq!(
        model["attempt"]["level_series"].as_array().unwrap().len(),
        32
    );
    assert_eq!(model["attempt"]["level_series"][0]["from_depth"], 969);
    let (status, replay) = fixture.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(status, 200);
    assert_eq!(replay["text"], "model output\n");
    let (status, unfiltered) = fixture.get("/api/v1/client/status");
    assert_eq!(status, 200);
    assert_eq!(unfiltered["jobs"].as_array().unwrap().len(), 10);
    assert_eq!(unfiltered["truncated"], true);
}

fn scoped_status_pair(first_phase: wrq_runner::Phase) -> Fixture {
    Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        for (id, phase) in [
            ("first", first_phase),
            ("second", wrq_runner::Phase::Running),
        ] {
            let mut job = template.clone();
            job.id = id.into();
            job.source.worktree = "/pair".into();
            // Each job fits alone; together the names plus JSON fields cross 900,000 bytes.
            job.name = "x".repeat(450_000);
            job.phase = phase;
            job.ended_ms = (phase == wrq_runner::Phase::Ended).then_some(1);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    })
}

#[test]
fn scoped_status_omits_jobs_before_exceeding_the_limit() {
    let fixture = scoped_status_pair(wrq_runner::Phase::Ended);
    let (status, _, bytes) = fixture.raw("GET", "/api/v1/client/status?worktree=%2Fpair");
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    assert!(
        bytes.len() <= 900_000,
        "status returned {} bytes",
        bytes.len()
    );
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["truncated"], true);
    assert_eq!(body["omitted"], 1);
    let jobs = body["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["id"], "second");
    assert_eq!(jobs[0]["phase"], "Running");
    let cursor = body["next"].as_str().unwrap();
    let (status, page) = fixture.get(&format!(
        "/api/v1/client/ls?worktree=%2Fpair&before={cursor}"
    ));
    assert_eq!(status, 200);
    let jobs = page["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["id"], "first");
    assert_eq!(jobs[0]["phase"], "Ended");
}

#[test]
fn scoped_status_omits_live_jobs_when_they_alone_are_too_large() {
    let fixture = scoped_status_pair(wrq_runner::Phase::Running);
    let (status, _, bytes) = fixture.raw("GET", "/api/v1/client/status?worktree=%2Fpair");
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    assert!(
        bytes.len() <= 900_000,
        "status returned {} bytes",
        bytes.len()
    );
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["truncated"], true);
    assert_eq!(body["omitted"], 1);
    let jobs = body["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["phase"], "Running");
}

#[test]
fn oversized_status_omits_the_job_in_every_scope() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "x".repeat(1_100_000);
    });
    for path in [
        "/api/v1/client/status",
        "/api/v1/client/status?worktree=%2Fa",
    ] {
        let (status, _, body) = fixture.raw("GET", path);
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["truncated"], true);
        assert_eq!(body["omitted"], 1);
    }
}

#[test]
fn status_caps_a_single_oversized_level_record() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        let mut attempt =
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after("job-1", 0, &[]));
        let mut level = crate::level_facts_tests::record("level", 1);
        level.kind = "x".repeat(1_100_000);
        attempt.level_series.push(level);
        job.attempt = Some(attempt);
    });
    let (status, body) = fixture.get("/api/v1/client/status?worktree=%2Fa");
    assert_eq!(status, 200);
    assert_eq!(body["truncated"], true);
    assert_eq!(
        body["jobs"][0]["attempt"]["level_series"],
        serde_json::json!([])
    );
}

#[test]
fn status_limits_large_ended_records_by_bytes() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut template = coordinator.state.jobs["job-1"].clone();
        template.references.push(crate::JobReference {
            source: template.source.clone(),
            name: "large-model-name".repeat(1000),
            submitted_ms: Some(1),
        });
        for n in 0..150 {
            let mut job = template.clone();
            job.id = format!("ended-{n:03}");
            job.phase = wrq_runner::Phase::Ended;
            job.ended_ms = Some(n);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let (status, body) = fixture.get("/api/v1/client/status");
    assert_eq!(status, 200, "{body}");
    let jobs = body["jobs"].as_array().unwrap();
    assert!(jobs.len() < 101);
    assert_eq!(body["job_counts"]["ended"], 150);
    assert!(jobs.iter().any(|job| job["id"] == "job-1"));
    assert_eq!(jobs[1]["id"], "ended-149");
}

#[test]
fn client_ls_limits_ended_jobs_in_large_snapshot() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        // With the four active jobs this is one more than the explicit maximum of 200.
        for n in 0..197 {
            let mut job = template.clone();
            job.id = format!("ended-{n:05}");
            job.phase = wrq_runner::Phase::Ended;
            job.submitted_ms = n;
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
        for (id, phase) in [
            ("running", wrq_runner::Phase::Running),
            ("stopping", wrq_runner::Phase::Stopping),
            ("paused", wrq_runner::Phase::Paused),
        ] {
            let mut job = template.clone();
            job.id = id.into();
            job.phase = phase;
            coordinator.state.jobs.insert(id.into(), job);
        }
    });
    let (status, body) = fixture.get("/api/v1/client/ls");
    assert_eq!(status, 200);
    let jobs = body["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 50);
    for (index, id) in ["job-1", "running", "stopping", "paused"]
        .iter()
        .enumerate()
    {
        assert_eq!(jobs[index]["id"], *id);
    }
    assert_eq!(jobs[4]["id"], "ended-00196");
    assert_eq!(jobs[49]["id"], "ended-00151");
    assert!(!jobs.iter().any(|job| job["id"] == "ended-00000"));
    let mut ids: Vec<String> = jobs
        .iter()
        .map(|job| job["id"].as_str().unwrap().to_owned())
        .collect();
    let mut next = body["next"].as_str().map(str::to_owned);
    assert_eq!(next.as_deref(), Some("ended-00151"));
    for size in [137, 14] {
        let cursor = next.take().unwrap();
        let (status, page) = fixture.get(&format!("/api/v1/client/ls?limit=137&before={cursor}"));
        assert_eq!(status, 200);
        let jobs = page["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), size);
        ids.extend(
            jobs.iter()
                .map(|job| job["id"].as_str().unwrap().to_owned()),
        );
        next = page["next"].as_str().map(str::to_owned);
    }
    assert_eq!(next, None);
    let mut expected: Vec<String> = ["job-1", "running", "stopping", "paused"]
        .iter()
        .map(|id| (*id).to_owned())
        .collect();
    expected.extend((0..197).rev().map(|n| format!("ended-{n:05}")));
    assert_eq!(ids, expected);
    let (status, body) = fixture.get("/api/v1/client/ls?before=missing");
    assert_ne!(status, 200);
    assert!(body.to_string().contains("missing"));
    let (status, body) = fixture.get("/api/v1/client/ls?limit=999");
    assert_eq!(status, 200);
    assert_eq!(body["jobs"].as_array().unwrap().len(), 200);
    let (status, _) = fixture.get("/api/v1/client/ls?limit=0");
    assert_eq!(status, 400);
    let (status, _) = fixture.get("/api/v1/client/ls?limit=invalid");
    assert_eq!(status, 400);
    let (status, body) = fixture.get("/api/v1/client/ls?worktree=%2Fmissing");
    assert_eq!(status, 200);
    assert_eq!(body["jobs"].as_array().unwrap().len(), 0);
    assert!(body.get("next").is_none());
    let (status, body) = fixture.get("/api/v1/client/ls?id=ended-00000");
    assert_eq!(status, 200);
    assert_eq!(body["jobs"][0]["id"], "ended-00000");
}
