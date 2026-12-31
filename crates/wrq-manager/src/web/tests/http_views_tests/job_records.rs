#[test]
fn disk_write_view_uses_threshold_and_unknown_level() {
    let mut policy = wrq_core::DiskPolicy::default();
    assert!(crate::http_views::disk_writes_view(&policy, None).is_none());
    policy.device = Some("nvme0n1".into());
    let reading = |today| wrq_core::DiskWriteReading {
        device: "nvme0n1".into(),
        sampled_at: Some(crate::service::now_unix()),
        written_today_bytes: today,
        written_24h_bytes: Some(3_400_000_000_000),
        window: Some(std::time::Duration::from_hours(24)),
        approximate: Some(true),
    };
    for (today, level) in [
        (Some(6_000_000_000_000), Some("ok")),
        (Some(6_000_000_000_001), Some("warn")),
        (None, None),
    ] {
        let view = crate::http_views::disk_writes_view(&policy, Some(&reading(today))).unwrap();
        assert_eq!(view.get("level").and_then(Value::as_str), level);
        assert_eq!(view["warn_bytes"], 6_000_000_000_000u64);
    }
    for (bytes, text) in [
        (0, "0 B"),
        (999, "999 B"),
        (1500, "1.5 KB"),
        (1_500_000, "1.5 MB"),
        (1_500_000_000, "1.5 GB"),
        (1_500_000_000_000, "1.5 TB"),
    ] {
        let view =
            crate::http_views::disk_writes_view(&policy, Some(&reading(Some(bytes)))).unwrap();
        assert!(view["text"]
            .as_str()
            .unwrap()
            .contains(&format!("written today {text}")));
    }
    let no_reading = crate::http_views::disk_writes_view(&policy, None).unwrap();
    assert!(no_reading.get("level").is_none());
    assert!(no_reading["written_today_bytes"].is_null());
    let mut wrong = reading(Some(1));
    wrong.device = "other".into();
    assert_eq!(
        crate::http_views::disk_writes_view(&policy, Some(&wrong)).unwrap(),
        no_reading
    );
}

#[test]
fn job_view_exposes_known_written_bytes() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    for expected in [None, Some(0), Some(123)] {
        job.written_bytes = expected;
        let view = crate::http_views::job(&coordinator.state, &job, "fixture", false).unwrap();
        assert_eq!(view.get("written_bytes").and_then(Value::as_u64), expected);
        let _: wrq_api::types::JobListRecord = serde_json::from_value(view).unwrap();
    }
}

#[test]
fn running_job_view_exposes_live_written_bytes_instead_of_previous_total() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.phase = wrq_runner::Phase::Running;
    job.written_bytes = Some(999);
    job.attempt = Some(serde_json::from_value(json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(0).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0, "usage":{"cpu_millis":0, "peak_cpu_millis":0, "memory":0, "peak_memory":0, "written_bytes":100}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
    let view = crate::http_views::job(&coordinator.state, &job, "fixture", false).unwrap();
    assert_eq!(view["written_bytes"], 100);
}

#[test]
fn job_detail_publishes_container_writes_for_running_and_ended_attempts() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    let writes = json!({"job": 104_857_600, "db": 0});
    let view = |job: &crate::Job| {
        crate::http_views::job(&coordinator.state, job, "fixture", true).unwrap()
    };
    assert!(view(&job).get("container_written_bytes").is_none());
    job.attempt = Some(
        serde_json::from_value(json!({
            "host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(0).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0,
            "usage":{"cpu_millis":0, "peak_cpu_millis":0, "memory":0, "peak_memory":0,
                "container_written_bytes": writes},
            "last_output_at":null, "steps":[], "diagnostics":[]
        }))
        .unwrap(),
    );
    for phase in [wrq_runner::Phase::Running, wrq_runner::Phase::Ended] {
        job.phase = phase;
        let detail: wrq_api::types::JobDetail = serde_json::from_value(view(&job)).unwrap();
        assert_eq!(
            serde_json::to_value(detail).unwrap()["container_written_bytes"],
            writes
        );
    }
}

#[test]
fn job_view_exposes_running_scratch_only() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.phase = wrq_runner::Phase::Running;
    job.attempt = Some(serde_json::from_value(json!({"host":"fixture", "scratch_dir":"/srv/ci/scratch/instance/project/job", "started_at":wrq_core::UnixMillis::from_millis(0).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0, "usage":{"cpu_millis":0, "peak_cpu_millis":0, "memory":0, "peak_memory":0}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
    let view = crate::http_views::job(&coordinator.state, &job, "fixture", true).unwrap();
    assert_eq!(view["scratch_dir"], "/srv/ci/scratch/instance/project/job");
    let _: wrq_api::types::PageJobRecord = serde_json::from_value(view).unwrap();
    job.phase = wrq_runner::Phase::Ended;
    let view = crate::http_views::job(&coordinator.state, &job, "fixture", true).unwrap();
    assert!(view.get("scratch_dir").is_none());
    job.phase = wrq_runner::Phase::Running;
    job.attempt.as_mut().unwrap().scratch_dir = None;
    let view = crate::http_views::job(&coordinator.state, &job, "fixture", true).unwrap();
    assert!(view.get("scratch_dir").is_none());
}

// r[verify api.ci-source]
#[test]
fn job_view_exposes_forgejo_source() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.forgejo = Some(crate::ForgejoSource {
        forge_name: None,
        forge: "forgejo".into(),
        repo_id: 2,
        run_id: 99,
        project: "team/demo".into(),
        commit: Some("3a4b5c6d".into()),
        run: Some(2739),
        r#ref: Some("main".into()),
        branch: None,
        branch_checked: false,
        run_url: Some("https://git.example/runs/2739".into()),
        title: None,
        workflow_id: None,
        actor: Some("pusher".into()),
        event: Some("push".into()),
        resolved_repository: true,
    });
    job.forgejo.as_mut().unwrap().workflow_id = Some("ci.yml".into());
    let view = crate::http_views::job(&coordinator.state, &job, "fixture", false).unwrap();
    assert_eq!(view["forgejo"]["workflow_id"], "ci.yml");
    assert_eq!(view["forgejo"]["project"], "team/demo");
    assert_eq!(view["forgejo"]["run"], 2739);
    assert_eq!(view["forgejo"]["run_url"], "https://git.example/runs/2739");
    assert_eq!(view["forgejo"]["actor"], "pusher");
    assert_eq!(view["forgejo"]["event"], "push");
    let source: wrq_api::types::ClientForgejoSource =
        serde_json::from_value(serde_json::to_value(&job.forgejo).unwrap()).unwrap();
    assert_eq!(source.actor.flatten().as_deref(), Some("pusher"));
    assert_eq!(source.event.flatten().as_deref(), Some("push"));

    job.forgejo.as_mut().unwrap().forge_name = Some("internal".into());
    let detail = crate::http_views::job(&coordinator.state, &job, "fixture", true).unwrap();
    assert_eq!(detail["forgejo"]["forge_name"], "internal");
    let list = crate::http_views::job(&coordinator.state, &job, "fixture", false).unwrap();
    assert!(list["forgejo"]["forge_name"].is_null());
}

// r[verify api.ci-source]
#[test]
fn named_ci_source_is_visible_in_http_and_exec_job_lists() {
    for multiple in [false, true] {
        let fixture = Fixture::with_state(|coordinator| {
            let state = &mut coordinator.state;
            let mut config = state.ledger.config().clone();
            let forge =
                crate::forgejo_ci_tests::host("https://internal.invalid", "/unused", "/unused")
                    .forges
                    .remove("forgejo")
                    .unwrap();
            config.forges.insert("internal".into(), forge.clone());
            if multiple {
                config.forges.insert("external".into(), forge);
            }
            state.ledger.reload(config);
            state.legacy_ci = crate::forge_adapter::LegacyCi::Named("internal".into());
            state.jobs.get_mut("job-1").unwrap().forgejo =
                Some(crate::http_tests::forgejo_source());
            for verb in ["ls", "status"] {
                let reply = coordinator.handle(&crate::Request::new(verb), 0).unwrap();
                assert_eq!(
                    reply.jobs[0]
                        .forgejo
                        .as_ref()
                        .unwrap()
                        .forge_name
                        .as_deref(),
                    multiple.then_some("internal"),
                );
            }
        });
        for path in ["/api/v1/jobs", "/api/v1/client/ls", "/api/v1/client/status"] {
            let (status, body) = fixture.get(path);
            assert_eq!(status, 200, "{path}: {body}");
            let rows = if path == "/api/v1/jobs" {
                &body
            } else {
                &body["jobs"]
            };
            assert_eq!(
                rows[0]["forgejo"]["forge_name"].as_str(),
                multiple.then_some("internal"),
                "{path}: {rows}"
            );
        }
        for path in [
            "/api/v1/jobs/job-1",
            "/api/v1/client/ls?id=job-1",
            "/api/v1/client/status?id=job-1",
        ] {
            let (status, body) = fixture.get(path);
            assert_eq!(status, 200, "{path}: {body}");
            let job = if path == "/api/v1/jobs/job-1" {
                &body
            } else {
                &body["jobs"][0]
            };
            assert_eq!(job["forgejo"]["forge_name"], "internal");
        }
    }
}

#[test]
fn rounded_admission_round_trips_the_contract_and_job_view() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    let mut admission = wrq_core::Admission {
        id: wrq_core::JobId::new(&job.id),
        cpus: vec![0, 1, 2, 3],
        cpu_rounded_from: Some(3),
        borrowed: Vec::new(),
        memory_mib: 128,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: 1024,
        tests_pool: None,
    };
    let wire = serde_json::to_value(&admission).unwrap();
    let contract: wrq_api::types::Admission = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(contract).unwrap(), wire);
    job.record_admission(&admission, None, None);
    let wire = serde_json::to_value(job.admitted.as_ref().unwrap()).unwrap();
    let contract: wrq_api::types::ClientAdmitted = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(contract).unwrap(), wire);
    assert_eq!(wire["cpu_rounding"], "asked 3 CPUs, got 4: whole cores");
    let view = crate::http_views::job(&coordinator.state, &job, "fixture", false).unwrap();
    assert_eq!(view["cpu_rounding"], wire["cpu_rounding"]);
    let page: wrq_api::types::JobListRecord = serde_json::from_value(view).unwrap();
    assert_eq!(
        page.cpu_rounding.as_deref(),
        Some("asked 3 CPUs, got 4: whole cores")
    );
    admission.cpu_rounded_from = Some(1);
    admission.cpus = vec![0, 1];
    job.record_admission(&admission, None, None);
    assert_eq!(
        job.admitted.as_ref().unwrap().cpu_rounding.as_deref(),
        Some("asked 1 CPU, got 2: whole cores")
    );
    admission.cpu_rounded_from = None;
    job.record_admission(&admission, None, None);
    let wire = serde_json::to_value(job.admitted.as_ref().unwrap()).unwrap();
    assert!(wire.get("cpu_rounding").is_none());
    assert!(wire.get("cpu_rounded_from").is_none());
    let _: wrq_api::types::ClientAdmitted = serde_json::from_value(wire).unwrap();
}

#[test]
fn common_list_record_matches_existing_job_fields_for_three_kinds() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[container]\nmemory_cap='64MiB'").unwrap());
    let mut running = coordinator.state.jobs["job-1"].clone();
    running.phase = wrq_runner::Phase::Running;
    running.platforms = Some(vec!["linux/amd64".into()]);
    running.cpu_ids = vec![0, 1];
    running.admitted = Some(crate::Admitted {
        cpu_rounded_from: None,
        cpu_rounding: None,
        cpus: 1,
        pool_size: Some(2),
        pool_lent: false,
        memory_mib: 64,
        cap_secs: None,
        disk_cap_mib: None,
    });
    let mut held = running.clone();
    held.phase = wrq_runner::Phase::Queued;
    held.held = Some("waiting for approval".into());
    held.admitted = None;
    let mut stopping = running.clone();
    stopping.phase = wrq_runner::Phase::Stopping;
    stopping.stopping_ms = Some(1000);
    let mut container = running.clone();
    container.phase = wrq_runner::Phase::Ended;
    container.outcome = Some(wrq_runner::Outcome::Failed(7));
    container.ended_ms = Some(2000);
    container.fault = Some("test fault".into());
    container.source.branch = Some("example".into());
    let mut quint = container.clone();
    quint.fault = None;
    quint.source.branch = None;
    quint.name = "q".into();
    quint.job_file = "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']".into();
    quint.tla = Some(wrq_core::TlaInput {
        configuration: "holder.qnt".into(),
        size: None,
        identity: "test".into(),
    });
    quint.size = Some(wrq_core::Size::Small);
    quint.admitted.as_mut().unwrap().cap_secs = Some(300);
    quint.outcome = Some(wrq_runner::Outcome::Passed);
    quint.expectation = Some(wrq_core::Expectation::Fail("Safe".into()));
    let mut paused = quint.clone();
    paused.phase = wrq_runner::Phase::Paused;
    paused.pause_requested = true;
    paused.outcome = Some(wrq_runner::Outcome::Paused("paused for test".into()));
    let mut seen = std::collections::BTreeSet::new();
    for job in [&container, &quint, &running, &held, &paused, &stopping] {
        let mut old = crate::http_views::job(&coordinator.state, job, "fixture", false).unwrap();
        for key in [
            "hold",
            "pause",
            "pause_requested",
            "platforms",
            "pool_size",
            "stopping_s",
            "cpu_ids",
            "expected",
            "cap_s",
            "position",
            "memory_note",
        ] {
            let value = &old[key];
            if !value.is_null() && *value != json!(false) && *value != json!([]) {
                seen.insert(key);
            }
        }
        let common: crate::http_views::CommonListRecord =
            serde_json::from_value(old.clone()).unwrap();
        old.as_object_mut().unwrap().remove("elapsed_s");
        old.as_object_mut().unwrap().remove("position");
        let new = serde_json::to_value(common).unwrap();
        assert_eq!(old, new);
    }
    assert_eq!(seen.len(), 11, "populated fields: {seen:?}");
}

#[test]
fn http_quint_job_displays_its_kind_and_size() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "q".into();
        job.job_file = "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']".into();
        job.size = Some(wrq_core::Size::Small);
        job.tla = Some(wrq_core::TlaInput {
            configuration: "holder.qnt".into(),
            size: None,
            identity: "test".into(),
        });
    });
    let (status, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    assert_eq!(job["kind"], "quint");
    assert_eq!(job["size"], "small");
}

#[test]
fn http_paused_tla_records_show_the_explicit_memory_override() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::manager_tests::tla_submission());
        let id = request.submission.as_ref().unwrap().id.clone();
        coordinator.handle(&request, 0).unwrap();
        coordinator
            .state
            .ledger
            .withdraw(&wrq_core::JobId::new(&id));
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.phase = wrq_runner::Phase::Paused;
        job.outcome = Some(wrq_runner::Outcome::Paused("at its 300s cap".into()));
        job.resume = Some(crate::Resume {
            memory_mib: Some(2048),
            ..crate::Resume::default()
        });
    });
    let id = crate::manager_tests::tla_submission().id;
    let (status, job) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(status, 200);
    assert_eq!(job["state"], "paused");
    assert_eq!(job["outcome"], "paused");
    assert_eq!(job["mem_gib"], 2.0);
}

/// A paused TLA job of `kind`, as the page lists it.
fn paused_job(kind: wrq_runner::PauseKind) -> Value {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::manager_tests::tla_submission());
        let id = request.submission.as_ref().unwrap().id.clone();
        coordinator.handle(&request, 0).unwrap();
        coordinator
            .state
            .ledger
            .withdraw(&wrq_core::JobId::new(&id));
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.phase = wrq_runner::Phase::Paused;
        job.outcome = Some(wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
            kind,
            if kind == wrq_runner::PauseKind::Requested {
                "paused on request; checkpoint snapshot-2"
            } else {
                "at its 300s cap; checkpoint snapshot-2"
            },
        )));
        if kind == wrq_runner::PauseKind::Cap {
            job.prior_running_ms = 120_000;
            job.attempt = Some(serde_json::from_value(json!({
                "host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(1).to_utc_text().unwrap(), "ended_at":wrq_core::UnixMillis::from_millis(600_001).to_utc_text().unwrap(), "memory_limit":1024,
                "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
                "steps":[], "diagnostics":[],
                "facts":{"output_truncated":false,"exit_status":null,"signal":9,"elapsed_ms":180_000,"cap_exhausted":true,"tla":{"probe":{"queue_percent":41,"growth_percent":12,"expanding":true},"counts":null,"errors":[],"out_of_memory":false,"checkpoint":"scratch"}}
            })).unwrap());
        }
    });
    let id = crate::manager_tests::tla_submission().id;
    let detail = fixture.get(&format!("/api/v1/jobs/{id}")).1;
    let rows = fixture.get("/api/v1/jobs").1;
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap();
    assert_eq!(row["next_steps"], detail["next_steps"]);
    let summary = fixture.get(&format!("/api/v1/client/ls?id={id}")).1;
    let decoded: wrq_api::types::ClientJobSummary =
        serde_json::from_value(summary["jobs"][0].clone()).unwrap();
    assert_eq!(json!(decoded.next_steps), detail["next_steps"]);
    detail
}

#[test]
fn http_a_paused_job_carries_its_kind_and_text_and_a_cap_stop_its_facts() {
    use wrq_runner::PauseKind::{Cap, Interrupted, Requested, ResumeFailed};
    for kind in [Requested, Interrupted, ResumeFailed] {
        let job = paused_job(kind);
        assert_eq!(job["state"], "paused", "{}", kind.name());
        assert_eq!(job["pause"]["kind"], kind.name());
        let next_steps = job["next_steps"].as_array().unwrap();
        let id = job["id"].as_str().unwrap();
        assert_eq!(next_steps.len(), 4);
        assert_eq!(
            next_steps[2],
            if kind == ResumeFailed {
                format!("wrq cancel {id}")
            } else {
                format!("wrq tla resume {id}")
            }
        );
        if kind == Requested {
            assert_eq!(
                job["pause"]["text"],
                "paused on request; checkpoint snapshot-2"
            );
            assert!(next_steps[0]
                .as_str()
                .unwrap()
                .starts_with("Paused on request;"));
        } else {
            assert_eq!(
                job["pause"]["text"],
                "at its 300s cap; checkpoint snapshot-2"
            );
        }
        assert!(
            job["pause"]["tla"].is_null(),
            "only a cap stop carries the facts"
        );
    }
    let job = paused_job(Cap);
    assert_eq!(job["state"], "paused");
    assert_eq!(job["pause"]["kind"], "cap");
    assert!(job["next_steps"][2]
        .as_str()
        .unwrap()
        .contains("--size medium"));
    let facts = &job["pause"]["tla"];
    assert_eq!(facts["cap_s"], job["cap_s"], "the cap the job stopped at");
    assert!(facts["running_s"].is_u64(), "the time it ran");
    assert_eq!(facts["probe"]["queue_percent"], 41);
    let happened = job["next_steps"][0].as_str().unwrap();
    assert!(happened.contains("after 5m00s of running"), "{happened}");
    assert!(happened.contains("Queue probe: queue 41%"), "{happened}");
    assert!(
        facts.get("levels").is_none(),
        "the list carries no level series"
    );
}

#[test]
fn http_failed_supervisor_exposes_its_diagnostic_note() {
    let server = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.outcome = Some(wrq_runner::Outcome::Failed(1));
        job.attempt = Some(serde_json::from_value(json!({
            "host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(1000).to_utc_text().unwrap(), "ended_at":wrq_core::UnixMillis::from_millis(2000).to_utc_text().unwrap(), "memory_limit":0,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_at":"1970-01-01T00:00:01.000Z", "steps":[],
            "diagnostics":["supervisor failure: Quint preparation failed: typechecking failed; Error [QNT200]: bad model"]
        })).unwrap());
    });
    assert_eq!(
        server.get("/api/v1/jobs/job-1").1["note"],
        "Quint preparation failed: typechecking failed; Error [QNT200]: bad model"
    );
}

// r[verify api.job-detail]
#[test]
fn http_job_records_expose_sampled_container_count() {
    let server = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(json!({
            "host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(1000).to_utc_text().unwrap(), "ended_at":null, "memory_limit":134_217_728,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_at":"1970-01-01T00:00:01.000Z","steps":[],"diagnostics":[]
        })).unwrap());
        let mut old = job.clone();
        old.id = "job-legacy".into();
        job.attempt.as_mut().unwrap().usage.container_count = Some(3);
        coordinator.state.jobs.insert(old.id.clone(), old);
    });
    let (status, list) = server.get("/api/v1/jobs");
    assert_eq!(status, 200);
    let list = list.as_array().unwrap();
    for (id, count) in [("job-1", json!(3)), ("job-legacy", Value::Null)] {
        let (status, detail) = server.get(&format!("/api/v1/jobs/{id}"));
        assert_eq!(status, 200);
        assert_eq!(detail["container_count"], count);
        let entry = list.iter().find(|job| job["id"] == id).unwrap();
        assert_eq!(entry["container_count"], count);
    }
}

#[test]
fn http_a_job_that_is_not_paused_has_no_pause() {
    let fixture = Fixture::with_state(|_| {});
    let (_, job) = fixture.get("/api/v1/jobs/job-1");
    assert!(job["pause"].is_null());
}

// r[verify api.model-expectation]
#[test]
fn http_tla_unexpected_result_has_its_own_outcome() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::manager_tests::tla_submission());
        let id = request.submission.as_ref().unwrap().id.clone();
        coordinator.handle(&request, 0).unwrap();
        coordinator
            .state
            .ledger
            .withdraw(&wrq_core::JobId::new(&id));
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Unexpected);
    });
    let id = crate::manager_tests::tla_submission().id;
    assert_eq!(
        fixture.get(&format!("/api/v1/jobs/{id}")).1["outcome"],
        "unexpected"
    );
}
