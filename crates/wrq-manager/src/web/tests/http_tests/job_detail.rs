#[test]
fn http_job_detail_declared_cpus_keeps_original_request() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.name = "gate".into();
        job.job_file = "[jobs.gate]\nkind='container'\ncpus=3\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n".into();
        job.admitted = Some(serde_json::from_value(serde_json::json!({"cpus":4, "cpu_rounded_from":3, "pool_size":null, "memory_mib":128, "cap_secs":null, "disk_cap_mib":null})).unwrap());
    });
    let (status, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    assert_eq!(detail["cpus"], 3);
    assert_eq!(detail["declared_cpus"], 3);
    assert_eq!(detail["admitted_cpus"], 4);
    let plain = Fixture::new();
    let (_, detail) = plain.get("/api/v1/jobs/job-1");
    assert_eq!(detail["declared_cpus"], detail["cpus"]);
    assert!(detail["admitted_cpus"].is_null());
}

#[test]
fn http_job_detail_reports_usage_profile_minimum() {
    let fixture = Fixture::new();
    let (status, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    assert_eq!(detail["usage_profile"]["attempts_used"], 0);
    assert_eq!(
        detail["usage_profile"]["reason"],
        "needs 3 earlier runs, has 0"
    );
    assert!(detail["usage_profile"]["steps"].is_null());
}

#[test]
fn http_job_detail_usage_profile_from_recent_attempts() {
    use crate::sample_store::{ContainerId, Sample, SampleStore};
    let fixture = Fixture::with_state(|coordinator| {
        let now = crate::service::now();
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "gate".into();
        job.job_file = "[jobs.gate]\nkind='container'\ncpus=3\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n".into();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(now - 15000).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
        let template = job.clone();
        let key = template.figures_key().unwrap();
        let figures = crate::run_figures::RunFigures {
            cpu_mean: 1.0,
            cpu_median: 1.0,
            cpu_p90: 1.0,
            cpu_peak: 1.0,
            memory_peak: 0,
            memory_summed: true,
            throttled_usec: 0,
            contended_share: None,
            frozen_usec: 0,
        };
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        for (ts, cpu) in [(now - 15000, 1.0), (now - 5000, 2.0)] {
            store
                .write(&Sample {
                    container: ContainerId {
                        job_id: "job-1".into(),
                        container_id: "current".into(),
                    },
                    ts_ms: i64::try_from(ts).unwrap(),
                    cpu_usage: cpu,
                    memory_usage: 0,
                    cpu_max: None,
                    interval_ms: None,
                    reading_count: None,
                    memory_max: None,
                    job_name: None,
                    source_project: None,
                    kind: None,
                    host: None,
                    pool: None,
                    service: None,
                    cpu_throttled_usec: None,
                    cpu_pressure_usec: None,
                    host_cpu_pressure: Vec::new(),
                    memory_peak: None,
                    final_cpu_usec: None,
                    final_sample: false,
                })
                .unwrap();
        }
        for n in 0..4 {
            let id = format!("past-{n}");
            let mut past = template.clone();
            past.id.clone_from(&id);
            past.phase = wrq_runner::Phase::Ended;
            past.admitted = Some(serde_json::from_value(serde_json::json!({"cpus":4, "cpu_rounded_from":3, "pool_size":null, "memory_mib":128, "cap_secs":null, "disk_cap_mib":null})).unwrap());
            past.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(1000).to_utc_text().unwrap(), "ended_at":wrq_core::UnixMillis::from_millis(41000).to_utc_text().unwrap(), "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
            coordinator.state.jobs.insert(id.clone(), past);
            store
                .save_figures(&id, 0, Some(&key), "passed", 41000 + n, &figures)
                .unwrap();
            if n == 3 {
                continue;
            }
            for (ts, cpu) in [(1000, 4.0), (11000, 1.0), (21000, 0.5)] {
                store
                    .write(&Sample {
                        container: ContainerId {
                            job_id: id.clone(),
                            container_id: "c".into(),
                        },
                        ts_ms: ts,
                        cpu_usage: cpu,
                        memory_usage: 0,
                        job_name: None,
                        source_project: None,
                        kind: None,
                        host: None,
                        pool: None,
                        service: None,
                        cpu_throttled_usec: None,
                        cpu_pressure_usec: None,
                        host_cpu_pressure: Vec::new(),
                        memory_peak: None,
                        final_cpu_usec: None,
                        final_sample: false,
                        interval_ms: None,
                        reading_count: None,
                        cpu_max: None,
                        memory_max: None,
                    })
                    .unwrap();
            }
        }
    });
    let (status, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    let profile = &detail["usage_profile"];
    assert_eq!(profile["attempts_used"], 3);
    assert_eq!(profile["coverage"], "partial");
    assert_eq!(profile["missing_attempts"][0][0], "past-3");
    assert_eq!(profile["steps"][0]["cpu"], 3.0);
    assert_eq!(profile["steps"][0]["attempts"], 3);
    assert_eq!(profile["position"]["cpu_now"], 1.0);
    assert_eq!(profile["position"]["expected_max"], 0.5);
    assert_eq!(profile["own_steps"][0]["elapsed_s"], 0);
    assert_eq!(profile["own_steps"][0]["cpu"], 1.0);
    assert_eq!(profile["own_steps"][1]["elapsed_s"], 10);
    assert_eq!(profile["own_steps"][1]["cpu"], 2.0);
}

#[test]
fn http_ended_job_detail_usage_profile_has_own_series() {
    use crate::sample_store::{ContainerId, Sample, SampleStore};
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "gate".into();
        job.job_file = "[jobs.gate]\nkind='container'\ncpus=3\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n".into();
        job.phase = wrq_runner::Phase::Ended;
        job.admitted = Some(serde_json::from_value(serde_json::json!({"cpus":4, "cpu_rounded_from":3, "pool_size":null, "memory_mib":128, "cap_secs":null, "disk_cap_mib":null})).unwrap());
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(1000).to_utc_text().unwrap(), "ended_at":wrq_core::UnixMillis::from_millis(21000).to_utc_text().unwrap(), "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
        coordinator
            .samples
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .write(&Sample {
                container: ContainerId {
                    job_id: "job-1".into(),
                    container_id: "c".into(),
                },
                ts_ms: 1000,
                cpu_usage: 4.0,
                memory_usage: 0,
                job_name: None,
                source_project: None,
                kind: None,
                host: None,
                pool: None,
                service: None,
                cpu_throttled_usec: None,
                cpu_pressure_usec: None,
                host_cpu_pressure: Vec::new(),
                memory_peak: None,
                final_cpu_usec: None,
                final_sample: false,
                interval_ms: None,
                reading_count: None,
                cpu_max: None,
                memory_max: None,
            })
            .unwrap();
    });
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(detail["declared_cpus"], 3);
    assert_eq!(detail["admitted_cpus"], 4);
    assert_eq!(detail["usage_profile"]["own_steps"][0]["cpu"], 4.0);
    assert!(detail["usage_profile"]["position"].is_null());
    assert_eq!(detail["usage_profile"]["attempts_used"], 0);
}

#[test]
fn http_job_detail_reports_sample_coverage() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(12345).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
    });
    let (status, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    assert_eq!(detail["resource_figures"]["coverage"], "unknown");
    assert_eq!(
        detail["resource_figures"]["missing_attempts"],
        serde_json::json!([0])
    );
    assert!(detail["resource_figures"]["aggregate"].is_null());
}

#[test]
fn http_ended_job_detail_includes_saved_attempt_figures() {
    use crate::sample_store::SampleStore;
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.attempt = Some(serde_json::from_value(serde_json::json!({
            "host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(100).to_utc_text().unwrap(), "ended_at":wrq_core::UnixMillis::from_millis(200).to_utc_text().unwrap(), "memory_limit":0,
            "usage":{"cpu_millis":1000,"peak_cpu_millis":1500,"memory":100,"peak_memory":200},
            "last_output_at":"1970-01-01T00:00:00.150Z", "steps":[{"timestamp":"1970-01-01T00:00:00.110Z","depth":1,"name":"compile","status":"started"}],
            "series":[{"timestamp_ms":150,"cpu_millis":1000,"memory":100,"containers":{}}], "diagnostics":[]
        })).unwrap());
        let figures = crate::run_figures::RunFigures {
            cpu_mean: 1.0,
            cpu_median: 1.0,
            cpu_p90: 1.5,
            cpu_peak: 2.0,
            memory_peak: 300,
            throttled_usec: 42,
            contended_share: Some(0.5),
            frozen_usec: 0,
            memory_summed: false,
        };
        coordinator
            .samples
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .save_figures("job-1", 0, None, "passed", 200, &figures)
            .unwrap();
    });
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(
        detail["resource_figures"]["attempts"][0]["figures"]["throttled_usec"],
        42
    );
    let typed: wrq_api::types::JobDetail = serde_json::from_value(detail.clone()).unwrap();
    assert_eq!(serde_json::to_value(&typed).unwrap(), detail);
    assert_eq!(typed.steps[0].name, "compile");
    assert_eq!(typed.series.len(), 1);
    assert!(typed.usage_profile.as_ref().unwrap().is_some());
    let figures = typed
        .resource_figures
        .unwrap()
        .unwrap()
        .attempts
        .remove(0)
        .figures
        .unwrap();
    assert_eq!(figures.contended_share, Some(Some(0.5)));
    assert_eq!(detail["resource_figures"]["coverage"], "unknown");
}

#[test]
fn http_job_detail_reports_partial_coverage_for_unknown_attempt_times() {
    use crate::sample_store::{ContainerId, Sample, SampleStore};
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt_number = 1;
        job.attempts.push(wrq_runner::AttemptEnd {
            attempt: 0,
            exit_code: Some(0),
            signal: wrq_runner::Signal::None,
            oom_killed: false,
            error: None,
            reason: wrq_runner::EndReason::Exited,
            ran_s: 1,
            started_at: Some(wrq_core::UnixMillis::from_millis(1)),
            ended_at: None,
            waited_s: None,
        });
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(12345).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
        coordinator
            .samples
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .write(&Sample {
                container: ContainerId {
                    job_id: "job-1".into(),
                    container_id: "c".into(),
                },
                ts_ms: 12346,
                cpu_usage: 2.0,
                memory_usage: 100,
                job_name: None,
                source_project: None,
                kind: None,
                host: None,
                pool: None,
                service: None,
                cpu_throttled_usec: None,
                cpu_pressure_usec: None,
                host_cpu_pressure: Vec::new(),
                memory_peak: None,
                final_cpu_usec: None,
                final_sample: false,
                interval_ms: None,
                reading_count: None,
                cpu_max: None,
                memory_max: None,
            })
            .unwrap();
    });
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(detail["resource_figures"]["coverage"], "partial");
    assert_eq!(
        detail["resource_figures"]["missing_attempts"],
        serde_json::json!([0])
    );
    assert_eq!(detail["resource_figures"]["aggregate"]["cpu_mean"], 2.0);
    assert_eq!(
        detail["resource_figures"]["partial_attempts"],
        serde_json::json!([1])
    );
}

#[test]
fn http_figures_unavailable_does_not_fail_job_detail() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let input = crate::http_figures::Input::new(&coordinator.state.jobs["job-1"]);
    let job = &coordinator.state.jobs["job-1"];
    let mut profile_value = serde_json::json!({});
    crate::http::add_usage_profile(
        None,
        &mut profile_value,
        job,
        coordinator.state.jobs.values(),
        &coordinator.state.ledger.config().admit_by_history,
        100,
    );
    assert!(profile_value["usage_profile"].is_null());
    assert_eq!(
        profile_value["usage_profile_unavailable"],
        "metric store unavailable"
    );
    let logged = AtomicBool::new(false);
    let mut value = serde_json::json!({"id":"job-1"});
    crate::http::attach_resource_figures(None, &logged, &mut value, &input, 100);
    assert_eq!(value["id"], "job-1");
    assert!(value["resource_figures"].is_null());
    assert_eq!(
        value["resource_figures_unavailable"],
        "metric store unavailable"
    );
    let path = dir.path().join("broken.sqlite");
    let store = crate::sample_store::SqliteSampleStore::open(&path).unwrap();
    rusqlite::Connection::open(path)
        .unwrap()
        .execute("DROP TABLE run_figures", [])
        .unwrap();
    let store = std::sync::Mutex::new(store);
    // Use a key with a query, so the missing table is observed even without attempts.
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.job_file = "[jobs.gate]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n".into();
    job.name = "gate".into();
    let input = crate::http_figures::Input::new(&job);
    crate::http::attach_resource_figures(Some(&store), &logged, &mut value, &input, 100);
    assert!(logged.load(Ordering::Relaxed));
    assert!(value["resource_figures"].is_null());
    assert_eq!(
        value["resource_figures_unavailable"],
        "metric store unavailable"
    );
}

#[test]
fn http_job_detail_reports_running_samples_and_recent_figures() {
    use crate::sample_store::{ContainerId, Sample, SampleStore};
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "gate".into();
        job.job_file = "[jobs.gate]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n".into();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(12345).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
        let key = crate::run_figures::FiguresKey::Container {
            project: job.source.project.clone(),
            job: job.name.clone(),
        };
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        store
            .write(&Sample {
                container: ContainerId {
                    job_id: "job-1".into(),
                    container_id: "c".into(),
                },
                ts_ms: 12345,
                cpu_usage: 2.0,
                memory_usage: 100,
                job_name: None,
                source_project: None,
                kind: None,
                host: None,
                pool: None,
                service: None,
                cpu_throttled_usec: None,
                cpu_pressure_usec: None,
                host_cpu_pressure: Vec::new(),
                memory_peak: None,
                final_cpu_usec: None,
                final_sample: false,
                interval_ms: None,
                reading_count: None,
                cpu_max: None,
                memory_max: None,
            })
            .unwrap();
        let figures = crate::run_figures::RunFigures {
            cpu_mean: 1.0,
            cpu_median: 1.0,
            cpu_p90: 1.5,
            cpu_peak: 2.0,
            memory_peak: 300,
            throttled_usec: 42,
            contended_share: None,
            frozen_usec: 0,
            memory_summed: false,
        };
        store
            .save_figures("older", 0, Some(&key), "passed", 1, &figures)
            .unwrap();
    });
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    let figures = &detail["resource_figures"];
    assert_eq!(figures["coverage"], "complete");
    assert_eq!(figures["aggregate"]["cpu_mean"], 2.0);
    assert_eq!(figures["aggregate"]["memory_peak"], 100.0);
    assert_eq!(figures["last_n"]["cpu_p90_median"], 1.5);
    assert_eq!(figures["last_n"]["memory_peak_max"], 300);
}

#[test]
fn http_job_detail_reports_current_attempt_start() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(12345).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
    });
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1").1["attempt_started_at"],
        "1970-01-01T00:00:12.345Z"
    );
}

#[test]
fn http_current_attempt_logs_keep_the_stable_job_url() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.attempt_number = 1;
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
    });
    write_log(
        &fixture.root.path().join("attempts/job-1-1"),
        &[(1, "Stdout", "current attempt", true)],
        true,
    );
    log(&fixture, &[(1, "Stdout", "old attempt", true)], true);
    assert_eq!(fixture.get("/api/v1/jobs/job-1").1["attempt_number"], 1);
    let (status, window) = fixture.get("/api/v1/jobs/job-1/log");
    assert_eq!(status, 200);
    assert_eq!(window["lines"], serde_json::json!(["current attempt"]));
    for route in [
        "/api/v1/jobs/job-1/log/raw",
        "/api/v1/jobs/job-1/tail?from=0",
    ] {
        let mut body = String::new();
        connect(&fixture, route).read_to_string(&mut body).unwrap();
        assert!(body.contains("current attempt"), "{body}");
        assert!(!body.contains("old attempt"), "{body}");
    }
}

#[test]
fn http_paused_job_keeps_its_state_when_runner_logs_expire() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Paused;
        job.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
        job.host = Some("fixture".into());
    });
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = "job-1".into();
    attempt.host = "fixture".into();
    attempt.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
    wrq_runner::save_attempt_to_db(&fixture.root.path().join("attempts"), &attempt).unwrap();

    crate::pool_service::cache(fixture.root.path(), &attempt, true).unwrap();

    assert_eq!(fixture.get("/api/v1/jobs/job-1/log?from=0").0, 410);
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(detail["state"], "paused");
    assert_eq!(detail["outcome"], "paused");
}
