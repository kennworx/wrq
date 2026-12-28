use crate::http_tests::Fixture;
use serde_json::{json, Value};

#[path = "http_views_legacy_types_tests.rs"]
pub(crate) mod legacy;

#[test]
fn disk_write_view_uses_threshold_and_unknown_level() {
    let mut policy = wrq_core::DiskPolicy::default();
    assert!(crate::http_views::disk_writes_view(&policy, None).is_none());
    policy.device = Some("nvme0n1".into());
    let reading = |today| wrq_core::DiskWriteReading {
        device: "nvme0n1".into(),
        sampled_at_ms: Some(crate::service::now()),
        written_today_bytes: today,
        written_24h_bytes: Some(3_400_000_000_000),
        window_secs: Some(86_400),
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
    job.attempt = Some(serde_json::from_value(json!({"host":"fixture", "started_ms":0, "ended_ms":null, "memory_limit":0, "usage":{"cpu_millis":0, "peak_cpu_millis":0, "memory":0, "peak_memory":0, "written_bytes":100}, "last_output_ms":null, "steps":[], "diagnostics":[]})).unwrap());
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
            "host":"fixture", "started_ms":0, "ended_ms":null, "memory_limit":0,
            "usage":{"cpu_millis":0, "peak_cpu_millis":0, "memory":0, "peak_memory":0,
                "container_written_bytes": writes},
            "last_output_ms":null, "steps":[], "diagnostics":[]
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
    job.attempt = Some(serde_json::from_value(json!({"host":"fixture", "scratch_dir":"/srv/ci/scratch/instance/project/job", "started_ms":0, "ended_ms":null, "memory_limit":0, "usage":{"cpu_millis":0, "peak_cpu_millis":0, "memory":0, "peak_memory":0}, "last_output_ms":null, "steps":[], "diagnostics":[]})).unwrap());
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
        project: "sergey/ruex".into(),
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
    assert_eq!(view["forgejo"]["project"], "sergey/ruex");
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
        request.submission = Some(crate::coordinator_tests::tla_submission());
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
    let id = crate::coordinator_tests::tla_submission().id;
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
        request.submission = Some(crate::coordinator_tests::tla_submission());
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
                "host":"fixture", "started_ms":1, "ended_ms":600_001, "memory_limit":1024,
                "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
                "steps":[], "diagnostics":[],
                "facts":{"output_truncated":false,"exit_status":null,"signal":9,"elapsed_ms":180_000,"cap_exhausted":true,"tla":{"probe":{"queue_percent":41,"growth_percent":12,"expanding":true},"counts":null,"errors":[],"out_of_memory":false,"checkpoint":"scratch"}}
            })).unwrap());
        }
    });
    let id = crate::coordinator_tests::tla_submission().id;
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
            "host":"fixture", "started_ms":1000, "ended_ms":2000, "memory_limit":0,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_ms":1000, "steps":[],
            "diagnostics":["supervisor failure: Quint preparation failed: typechecking failed; Error [QNT200]: bad model"]
        })).unwrap());
    });
    assert_eq!(
        server.get("/api/v1/jobs/job-1").1["note"],
        "Quint preparation failed: typechecking failed; Error [QNT200]: bad model"
    );
}

#[test]
fn http_job_records_expose_sampled_container_count() {
    let server =
        Fixture::with_state(|coordinator| {
            let job = coordinator.state.jobs.get_mut("job-1").unwrap();
            job.phase = wrq_runner::Phase::Running;
            job.attempt = Some(serde_json::from_value(json!({
            "host":"fixture", "started_ms":1000, "ended_ms":null, "memory_limit":134_217_728,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_ms":1000,"steps":[],"diagnostics":[]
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

#[test]
fn http_tla_unexpected_result_has_its_own_outcome() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::coordinator_tests::tla_submission());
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
    let id = crate::coordinator_tests::tla_submission().id;
    assert_eq!(
        fixture.get(&format!("/api/v1/jobs/{id}")).1["outcome"],
        "unexpected"
    );
}

fn fixture(events: &Value) -> Fixture {
    Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(
            serde_json::from_value(json!({
                "host":"fixture", "started_ms":1000, "ended_ms":null, "memory_limit":134_217_728,
                "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
                "last_output_ms":1000,"steps":events,"diagnostics":[]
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

#[test]
fn http_step_links_match_exact_retained_start_markers() {
    let fixture = fixture(&json!([
        {"timestamp_ms":1000,"depth":1,"name":"compile","status":"started"},
        {"timestamp_ms":1000,"depth":2,"name":"compile","status":"started"},
        {"timestamp_ms":1000,"depth":3,"name":"omitted","status":"started"},
        {"timestamp_ms":1000,"depth":3,"name":"omitted","status":"passed in 2s"},
        {"timestamp_ms":1000,"depth":4,"name":"omitted","status":"started"}
    ]));
    let records: Vec<_> = ["ordinary compile output", "[step 1 compile: started]", "[step 02 compile: started]", "[step 3 omitted: passed in 2s]", "[step 4 omitted: started]"]
        .into_iter().enumerate().map(|(index,text)| json!({"sequence":index+1,"timestamp_ms":1000,"stream":"Stdout","text":text,"service":"job","newline":true})).collect();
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
        {"timestamp_ms":3000,"depth":1,"name":"compile","status":"passed in 2s"},
        {"timestamp_ms":4000,"depth":2,"name":"tests","status":"failed (exit 23) in 2s"},
        {"timestamp_ms":5000,"depth":1,"name":"orphan pass","status":"passed in 1s"},
        {"timestamp_ms":6000,"depth":1,"name":"orphan fail","status":"failed (exit 1) in 1s"},
        {"timestamp_ms":7000,"depth":1,"name":"instant","status":"passed in 0s"},
        {"timestamp_ms":2000,"depth":2,"name":"tests","status":"started"},
        {"timestamp_ms":1000,"depth":1,"name":"compile","status":"started"},
        {"timestamp_ms":7000,"depth":1,"name":"instant","status":"started"}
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
    ].into_iter().enumerate().map(|(index,(timestamp_ms,stream,text))| json!({"sequence":index+1,"timestamp_ms":timestamp_ms,"stream":stream,"text":text,"service":"job","newline":true})).collect();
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
        let mut submission = crate::coordinator_tests::tla_submission();
        submission.tla.as_mut().unwrap().size = Some(wrq_core::Size::Medium);
        request.submission = Some(submission);
        coordinator.handle(&request, 2000).unwrap();
    });
    let (status, jobs) = fixture.get("/api/v1/jobs");
    assert_eq!(status, 200);
    assert_eq!(jobs.as_array().unwrap().len(), 2);
    let id = crate::coordinator_tests::tla_submission().id;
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

#[test]
fn client_waiting_records_publish_snapshot_for_ls_and_status() {
    #[derive(serde::Deserialize)]
    struct Legacy {
        id: String,
    }
    let fixture = Fixture::with_state(|coordinator| {
        let config = wrq_core::HostConfig::parse(
            "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
        )
        .unwrap();
        coordinator.state.ledger = wrq_core::Ledger::new(config);
        let request = |name, cpus| wrq_core::JobRequest {
            id: wrq_core::JobId::new(name),
            kind: wrq_core::JobKind::Container,
            priority: None,
            cpus: Some(cpus),
            memory_mib: Some(1024),
            size: None,
        };
        coordinator
            .state
            .ledger
            .submit(request("running", 2))
            .unwrap();
        coordinator.state.ledger.admit_next().unwrap();
        coordinator
            .state
            .ledger
            .submit(request("job-1", 1))
            .unwrap();
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Queued;
    });
    for path in ["/api/v1/client/ls", "/api/v1/client/status"] {
        let (status, response) = fixture.get(path);
        assert_eq!(status, 200, "{response}");
        let job = response["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"] == "job-1")
            .unwrap();
        let waiting = &job["waiting"][0];
        assert_eq!(waiting["host"], "fixture");
        assert_eq!(waiting["numbers"]["needs_cpus"], 1);
        assert!(waiting["full"]
            .as_str()
            .unwrap()
            .contains("expected start unavailable for shared CPU pools"));
        assert_eq!(
            waiting["short"],
            "needs 1 CPU; 0 free of 2 general; — expected start unavailable for shared CPU pools"
        );
        let legacy: Legacy = serde_json::from_value(job.clone()).unwrap();
        assert_eq!(legacy.id, "job-1");
    }
}

#[test]
fn concise_room_reason_is_shared_by_hosts_list_and_queue_status() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut config = wrq_core::HostConfig::parse("[cpus]\ntla=[16,17,18,19,20,21,22,23,24,25,26,27]\ngeneral=[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true").unwrap();
        config.lend_tla_as_pool = true;
        let ledger = &mut coordinator.state.ledger;
        *ledger = wrq_core::Ledger::new(config);
        let request = |name, cpus| wrq_core::JobRequest {
            id: wrq_core::JobId::new(name),
            kind: wrq_core::JobKind::Container,
            priority: None,
            cpus: Some(cpus),
            memory_mib: Some(128),
            size: None,
        };
        let readings = |lent| {
            (0..28)
                .map(|cpu| (cpu, [if cpu < 16 { 0.0 } else { lent }; 2]))
                .collect()
        };
        ledger.observe_cpu_loads(readings(0.0), 1_000);
        ledger.submit(request("fill", 16)).unwrap();
        assert_eq!(
            ledger.admit_next().unwrap().id,
            wrq_core::JobId::new("fill")
        );
        assert!(ledger.confirm_pool_start(&wrq_core::JobId::new("fill"), 1_000));
        ledger.observe_cpu_loads(readings(95.0), 401_000);
        ledger.submit(request("ramp", 1)).unwrap();
        let ramp = ledger.admit_next().unwrap().id;
        assert_eq!(ramp, wrq_core::JobId::new("ramp"));
        assert!(ledger.confirm_pool_start(&ramp, 401_000));
        ledger.observe_load_profile(
            ramp,
            "long job name ".repeat(350),
            Some(401_000),
            None,
            None,
        );
        ledger.submit(request("job-1", 8)).unwrap();
        assert!(ledger.admit_next().is_none());
    });
    let (status, response) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200, "{response}");
    let reason = response[0]["waiting"][0]["why"].as_str().unwrap();
    assert!(reason.len() < 300, "{reason}");
    assert!(reason.contains("settling (30 s)"), "{reason}");
    assert_eq!(
        reason.matches("needs 8, best pool has ").count(),
        1,
        "{reason}"
    );
    assert!(
        reason.contains("lent pool: admission brake holding"),
        "{reason}"
    );
    for path in [
        "/api/v1/client/ls",
        "/api/v1/client/status",
        "/api/v1/client/ls?id=job-1",
    ] {
        let (status, response) = fixture.get(path);
        assert_eq!(status, 200, "{response}");
        let waiting = &response["jobs"][0]["waiting"][0];
        assert_eq!(waiting["full"], reason);
        assert_ne!(waiting["truncated"], true);
    }
    let (status, response) = fixture.get("/api/v1/client/queue-status");
    assert_eq!(status, 200, "{response}");
    assert_eq!(
        response["head_waiting"],
        format!("#1 job-1 on fixture: {reason}")
    );
}

#[test]
fn tmpfs_queue_memory_split_preserves_previous_client_shape() {
    let fixture = Fixture::with_state(|coordinator| {
        let host = |cap| {
            wrq_core::HostConfig::parse(&format!(
            "[cpus]\ngeneral=[0,1]\ntla=[]\n[memory]\ntotal='30GiB'\nreserve='1GiB'\n[container]\nmemory_cap='{cap}GiB'"
        )).unwrap()
        };
        let ledger = &mut coordinator.state.ledger;
        *ledger = wrq_core::Ledger::new(host(9));
        let request = |name, memory| wrq_core::JobRequest {
            id: wrq_core::JobId::new(name),
            kind: wrq_core::JobKind::Container,
            priority: None,
            cpus: Some(2),
            memory_mib: Some(memory),
            size: None,
        };
        ledger
            .submit_with_tmpfs(request("job-1", 9216), "gate", 2624)
            .unwrap();
        ledger.submit(request("no-tmpfs", 128)).unwrap();
        ledger.reload(host(8));
    });
    let split = json!({"memory_mib": 9216, "tmpfs_mib": 2624});
    let reason = "11840 MiB (9216 MiB + 2624 MiB tmpfs) above the pool cap 8192 MiB";
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200, "{hosts}");
    let mut wait = hosts[0]["waiting"][0].clone();
    assert_eq!(wait["memory_split"], split);
    for key in ["waiting_for", "why", "short"] {
        assert!(wait[key].as_str().unwrap().contains(reason), "{wait}");
    }
    assert!(hosts[0]["waiting"][1].get("memory_split").is_none());
    let previous: legacy::LegacyWaiting = serde_json::from_value(wait.clone()).unwrap();
    wait.as_object_mut().unwrap().remove("memory_split");
    assert_eq!(serde_json::to_value(previous).unwrap(), wait);
    let _: wrq_api::types::Waiting = serde_json::from_value(wait).unwrap();

    let (status, mut queue) = fixture.get("/api/v1/client/queue-status");
    assert_eq!(status, 200, "{queue}");
    assert_eq!(queue["head_memory_split"], split);
    assert!(
        queue["head_waiting"].as_str().unwrap().contains(reason),
        "{queue}"
    );
    let previous: legacy::ClientQueueStatus = serde_json::from_value(queue.clone()).unwrap();
    queue.as_object_mut().unwrap().remove("head_memory_split");
    assert_eq!(serde_json::to_value(previous).unwrap(), queue);
    let _: wrq_api::types::ClientQueueStatus = serde_json::from_value(queue).unwrap();
}

#[test]
fn client_waiting_limits_hosts_and_marks_truncation() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut pool = crate::pool_config_tests::pool(&["linux/amd64"; 9]);
        pool.submit(wrq_core::PoolJob {
            name: None,
            source: None,
            request: wrq_core::JobRequest {
                id: wrq_core::JobId::new("job-1"),
                kind: wrq_core::JobKind::Container,
                priority: None,
                cpus: Some(1),
                memory_mib: Some(128),
                size: None,
            },
            platforms: None,
            volumes: std::collections::BTreeSet::new(),
            pinned: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            requires_privileged: false,
            ci: false,
        })
        .unwrap();
        coordinator.state.pool = Some(pool);
        coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Queued;
    });
    for path in ["/api/v1/client/ls", "/api/v1/client/status"] {
        let (status, response) = fixture.get(path);
        assert_eq!(status, 200, "{response}");
        let job = response["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"] == "job-1")
            .unwrap();
        assert_eq!(job["waiting"].as_array().unwrap().len(), 8);
        assert_eq!(job["waiting_truncated"], true);
        for record in job["waiting"].as_array().unwrap() {
            for key in ["host", "short", "full"] {
                assert!(record[key].as_str().unwrap().len() <= 512);
            }
        }
    }
}

#[test]
fn client_waiting_status_and_ls_obey_response_limits() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut pool = crate::pool_config_tests::pool(&["linux/amd64"; 8]);
        pool.hold_queue(wrq_core::QueueHold {
            since_ms: 0,
            reason: "x".repeat(600),
        });
        let template = coordinator.state.jobs["job-1"].clone();
        for index in 0..100 {
            let id = format!("waiting-{index:03}");
            pool.submit(wrq_core::PoolJob {
                source: None,
                name: None,
                request: wrq_core::JobRequest {
                    id: wrq_core::JobId::new(&id),
                    kind: wrq_core::JobKind::Container,
                    priority: None,
                    cpus: Some(1),
                    memory_mib: Some(128),
                    size: None,
                },
                platforms: None,
                volumes: std::collections::BTreeSet::new(),
                pinned: None,
                tmpfs_mib: 0,
                log_reserve_mib: 0,
                requires_privileged: false,
                ci: false,
            })
            .unwrap();
            let mut job = template.clone();
            job.id = id.clone();
            job.phase = wrq_runner::Phase::Queued;
            coordinator.state.jobs.insert(id, job);
        }
        coordinator.state.pool = Some(pool);
    });
    for path in ["/api/v1/client/ls?limit=200", "/api/v1/client/status"] {
        let (status, _, body) = fixture.raw("GET", path);
        assert_eq!(status, 200);
        assert!(body.len() <= 1_048_576, "{path}: {}", body.len());
        let response: serde_json::Value = serde_json::from_slice(&body).unwrap();
        if path.ends_with("status") {
            assert_eq!(response["truncated"], true);
            assert!(response["omitted"].as_u64().unwrap() > 0);
            let jobs = response["jobs"].as_array().unwrap();
            assert!(jobs.iter().any(|job| job["waiting"].is_array()));
            for job in jobs {
                assert_ne!(job["waiting_truncated"], true);
                if let Some(waiting) = job["waiting"].as_array() {
                    assert_eq!(waiting.len(), 8);
                }
            }
        } else {
            assert!(response["next"].is_string());
        }
    }
}

#[test]
fn client_waiting_clips_long_hold_reason_on_utf8_boundaries() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.hold_queue(wrq_core::QueueHold {
            since_ms: 0,
            reason: format!("quoted tests pool: actual room {}", "🙂".repeat(200)),
        });
        coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Queued;
    });
    let (status, response) = fixture.get("/api/v1/client/ls");
    assert_eq!(status, 200);
    let record = &response["jobs"][0]["waiting"][0];
    assert_eq!(record["truncated"], true);
    assert!(record["full"].as_str().unwrap().len() <= 512);
    assert!(record["short"].as_str().unwrap().len() <= 512);
    assert!(record["numbers"]["hold"]["reason"].as_str().unwrap().len() <= 512);
}

#[test]
fn waiting_estimate_contract_now_round_trip() {
    let estimate = wrq_core::WaitingEstimate {
        result: wrq_core::StartEstimate::Now,
        interchangeable_cpus: true,
        ignores_lending: true,
        ignores_shares: true,
        first_position_only: true,
    };
    let json = serde_json::to_value(&estimate).unwrap();
    assert_eq!(json["result"], json!({"state":"now"}));
    let typed: wrq_api::types::WaitingEstimate = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), json);
    let core: wrq_core::WaitingEstimate = serde_json::from_value(json).unwrap();
    assert_eq!(core, estimate);
}

#[test]
fn http_hosts_failed_drain_reports_holder_timing_unavailable() {
    #[derive(serde::Deserialize)]
    struct LegacyWaiting {
        id: String,
        waiting_for: Option<String>,
    }
    let fixture = Fixture::with_state(|coordinator| {
        let config = wrq_core::HostConfig::parse(
            "[cpus]\ntla=[0,1]\ngeneral=[]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n[sizes.medium]\ncpus=2\nmemory='1GiB'",
        )
        .unwrap();
        coordinator.state.ledger = wrq_core::Ledger::new(config);
        let request = |name, cpus| wrq_core::JobRequest {
            id: wrq_core::JobId::new(name),
            kind: wrq_core::JobKind::Tla,
            priority: None,
            cpus: None,
            memory_mib: None,
            size: Some(if cpus == 2 {
                wrq_core::Size::Medium
            } else {
                wrq_core::Size::Small
            }),
        };
        coordinator
            .state
            .ledger
            .submit(request("job-1", 2))
            .unwrap();
        coordinator.state.ledger.admit_next().unwrap();
        coordinator
            .state
            .ledger
            .submit(request("waiting", 1))
            .unwrap();
        let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
        attempt.phase = wrq_runner::Phase::Running;
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.job_file = "invalid".into();
        job.attempt = Some(crate::AttemptStatus::from(&attempt));
    });
    let (status, error) = fixture.get("/api/v1/queue");
    assert_eq!(status, 500, "{error}");
    for path in ["/api/v1/hosts", "/api/v1/ledger"] {
        let (status, hosts) = fixture.get(path);
        assert_eq!(status, 200);
        let wait = &hosts[0]["waiting"][0];
        let why = wait["why"].as_str().unwrap();
        assert!(why.ends_with("; — holder timing unavailable"), "{why}");
        assert_eq!(
            wait["short"],
            "needs 1 TLA CPU; 0 free of 2 TLA; — holder timing unavailable"
        );
        assert_eq!(
            wait["numbers"]["estimate"]["result"],
            json!({"state":"unavailable", "reason":"holder timing unavailable"})
        );
        assert!(wait["numbers"]["first_end"].is_null());
        let typed: wrq_api::types::Waiting = serde_json::from_value(wait.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), *wait);
        let legacy: LegacyWaiting = serde_json::from_value(wait.clone()).unwrap();
        assert_eq!(legacy.id, "waiting");
        assert!(legacy.waiting_for.is_some());
    }
}

#[test]
fn http_hosts_waiting_holder_timing_comes_from_drain_snapshot() {
    let fixture = Fixture::with_state(|coordinator| {
        let config = wrq_core::HostConfig::parse(
            "[cpus]\ntla=[0,1]\ngeneral=[]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n[sizes.medium]\ncpus=2\nmemory='1GiB'",
        )
        .unwrap();
        coordinator.state.ledger = wrq_core::Ledger::new(config);
        let request = |name, cpus| wrq_core::JobRequest {
            id: wrq_core::JobId::new(name),
            kind: wrq_core::JobKind::Tla,
            priority: None,
            cpus: None,
            memory_mib: None,
            size: Some(if cpus == 2 {
                wrq_core::Size::Medium
            } else {
                wrq_core::Size::Small
            }),
        };
        coordinator
            .state
            .ledger
            .submit(request("job-1", 2))
            .unwrap();
        coordinator.state.ledger.admit_next().unwrap();
        coordinator
            .state
            .ledger
            .submit(request("waiting", 1))
            .unwrap();
        for _ in 0..20 {
            coordinator.state.duration_history.record("gate", 580);
        }
        let now = crate::service::now();
        let attempt: wrq_runner::Attempt = serde_json::from_value(json!({
            "id":"job-1", "host":"fixture", "project_name":"fixture", "tree":".", "compose":"compose.yml", "service":"job",
            "source_project":"test", "source_worktree":"/a", "cpu_ids":[0,1], "memory_limit":1073741824,
            "phase":"Running", "outcome":null, "started_ms":now.saturating_sub(10_000), "ended_ms":null, "timeout_ms":1_080_000, "boot_id":"test",
            "outputs":[], "stop_reason":null, "cleaned":false,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_ms":null, "steps":[], "diagnostics":[], "log":[], "omitted":0, "seen":{}
        })).unwrap();
        let mut waiting = coordinator.state.jobs["job-1"].clone();
        waiting.id = "waiting".into();
        waiting.phase = wrq_runner::Phase::Queued;
        coordinator.state.jobs.insert(waiting.id.clone(), waiting);
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.job_file = job.job_file.replace("5s", "18m");
        job.attempt = Some(crate::AttemptStatus::from(&attempt));
    });
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    let wait = &hosts[0]["waiting"][0];
    let timing = &wait["numbers"]["first_end"];
    assert_eq!(timing["cap_secs"], 1080);
    let elapsed = timing["elapsed_secs"].as_u64().unwrap();
    assert!((10..=15).contains(&elapsed), "elapsed={elapsed}");
    let why = wait["why"].as_str().unwrap();
    let left = 1080 - elapsed;
    let expected = format!(
        "the first ends in about {}m{}s (cap 18m, ran {}s)",
        left / 60,
        left % 60,
        elapsed
    );
    assert!(why.contains(&expected), "{why}");
    let remaining = 580 - elapsed;
    let expected_start = format!(
        "expected start in about {}m{}s (estimate from the last 20 runs of gate: median 9m40s)",
        remaining / 60,
        remaining % 60
    );
    assert!(why.contains(&expected_start), "{why}");
    assert_eq!(wait["numbers"]["estimate"]["result"]["state"], "available");
    assert_eq!(wait["numbers"]["estimate"]["result"]["source"], "gate");
    assert_eq!(wait["numbers"]["estimate"]["result"]["in_secs"], remaining);
    for path in ["/api/v1/hosts", "/api/v1/ledger"] {
        let (status, records) = fixture.get(path);
        assert_eq!(status, 200);
        let record = &records[0]["waiting"][0];
        let typed: wrq_api::types::Waiting = serde_json::from_value(record.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), *record);
        assert_eq!(
            record["numbers"]["estimate"]["result"]["state"],
            "available"
        );
        let first = &record["numbers"]["first_end"];
        assert_eq!(
            first["in_secs"],
            1080 - first["elapsed_secs"].as_u64().unwrap()
        );
    }
    for path in ["/api/v1/client/ls", "/api/v1/client/status"] {
        let (status, response) = fixture.get(path);
        assert_eq!(status, 200);
        let jobs = response["jobs"].as_array().unwrap();
        let waiting = jobs.iter().find(|job| job["id"] == "waiting").unwrap();
        assert_eq!(
            waiting["waiting"][0]["numbers"]["estimate"]["result"]["state"],
            "available"
        );
        assert!(waiting["waiting"][0]["short"]
            .as_str()
            .unwrap()
            .contains("last 20 runs of gate"));
        let running = jobs.iter().find(|job| job["id"] == "job-1").unwrap();
        assert!(running.get("waiting").is_none());
    }
}

#[test]
fn ledger_host_waiting_numbers_and_contract_round_trip() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let ledger = &mut coordinator.state.ledger;
    *ledger = wrq_core::Ledger::new(config);
    let request = |name, cpus, memory_mib| wrq_core::JobRequest {
        id: wrq_core::JobId::new(name),
        kind: wrq_core::JobKind::Container,
        priority: None,
        cpus: Some(cpus),
        memory_mib: Some(memory_mib),
        size: None,
    };
    ledger.submit(request("full", 2, 6 * 1024)).unwrap();
    ledger.admit_next().unwrap();
    ledger.submit(request("waiting", 1, 2 * 1024)).unwrap();
    let holders = [wrq_core::HolderInfo {
        id: wrq_core::JobId::new("full"),
        cap_secs: 1080,
        elapsed_secs: 890,
    }];
    let mut input = coordinator.state.host_view_input();
    input.holders = &holders;
    let record = crate::http_views::host(&input, "fixture");
    let wait = &record["waiting"][0];
    assert_eq!(
        wait["why"],
        "#1 of 1, behind 0 jobs of higher priority; needs 1 CPU; 0 free of 2 general; 0 of 0 TLA CPUs lent; 2 general CPUs held by 1 job; needs 2.0 GiB; 1.0 GiB free of 7.0 GiB; memory held by 1 job; the first ends in about 3m10s (cap 18m, ran 14m50s)"
    );
    assert_eq!(
        wait["short"],
        "needs 1 CPU; 0 free of 2 general; needs 2.0 GiB; 1.0 GiB free of 7.0 GiB; the first ends in about 3m10s (cap 18m, ran 14m50s)"
    );
    assert_eq!(wait["numbers"]["first_end"]["elapsed_secs"], 890);
    assert_eq!(wait["numbers"]["position"], 1);
    assert_eq!(record["waiting"].as_array().unwrap().len(), 1);
    let typed: wrq_api::types::Waiting = serde_json::from_value(wait.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), *wait);
    for cap in [Some(1080), None] {
        let timings = [wrq_core::EstimateTiming {
            id: wrq_core::JobId::new("full"),
            name: "gate".into(),
            elapsed_secs: 890,
            cap_secs: cap,
            durations_secs: vec![],
        }];
        let mut with_timing = coordinator.state.host_view_input();
        with_timing.holders = &holders;
        with_timing.estimate_timings = Some(&timings);
        let record = crate::http_views::host(&with_timing, "fixture");
        let wait = &record["waiting"][0];
        let result = &wait["numbers"]["estimate"]["result"];
        assert_eq!(
            *result,
            json!({"state":"unavailable", "reason":"expected start unavailable for shared CPU pools"})
        );
        let typed: wrq_api::types::Waiting = serde_json::from_value(wait.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), *wait);
        let numbers: wrq_core::WaitingNumbers =
            serde_json::from_value(wait["numbers"].clone()).unwrap();
        assert_eq!(serde_json::to_value(numbers).unwrap(), wait["numbers"]);
    }
    coordinator.state.ledger.hold_queue(wrq_core::QueueHold {
        since_ms: 75_104_000,
        reason: "deploy".into(),
    });
    let record = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
    assert_eq!(
        record["waiting"][0]["why"],
        "queue held since 20:51:44 (deploy)"
    );
    coordinator.state.ledger = wrq_core::Ledger::new(coordinator.state.ledger.config().clone());
    coordinator
        .state
        .ledger
        .submit(request("full", 2, 1024))
        .unwrap();
    coordinator.state.ledger.admit_next().unwrap();
    coordinator
        .state
        .ledger
        .submit(request("cpu", 1, 1024))
        .unwrap();
    let cpu = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
    assert_eq!(
        cpu["waiting"][0]["why"],
        "#1 of 1, behind 0 jobs of higher priority; needs 1 CPU; 0 free of 2 general; 0 of 0 TLA CPUs lent; 2 general CPUs held by 1 job"
    );
}

#[test]
fn host_record_reports_cpu_topology() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
    )
    .unwrap();
    coordinator.state.ledger = wrq_core::Ledger::new(config);
    let mut topology = wrq_core::CpuTopology::parse(
        Some("0-1"),
        Some("2"),
        &[
            wrq_core::CpuFacts {
                id: 0,
                core_id: Some("0"),
                thread_siblings_list: Some("0-1"),
            },
            wrq_core::CpuFacts {
                id: 1,
                core_id: Some("0"),
                thread_siblings_list: Some("0-1"),
            },
        ],
    )
    .unwrap();
    topology.source = wrq_core::CpuTopologySource::Sysfs;
    coordinator.state.ledger.observe_topology(Some(topology));
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
    assert_eq!(host["topology_source"], "sysfs");
    assert_eq!(host["topology"][0]["id"], 0);
    assert_eq!(host["topology"][0]["kind"], "performance");
    assert_eq!(host["topology"][0]["siblings"], serde_json::json!([0, 1]));
    assert_eq!(host["topology"][0]["core_id"], 0);
    crate::http_tests::assert_host_contract(json!([host]));
    coordinator.state.ledger.observe_topology(None);
    let unknown = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
    assert_eq!(unknown["topology_source"], "unknown");
    assert_eq!(unknown["topology"][0]["kind"], "unknown");
    assert_eq!(unknown["topology"][0]["siblings"], serde_json::json!([]));
}

#[test]
fn pool_host_records_cpu_and_combined_waits() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    let job = |name, memory_mib| wrq_core::PoolJob {
        source: None,
        name: None,
        request: wrq_core::JobRequest {
            id: wrq_core::JobId::new(name),
            kind: wrq_core::JobKind::Container,
            priority: None,
            cpus: Some(1),
            memory_mib: Some(memory_mib),
            size: None,
        },
        platforms: None,
        volumes: std::collections::BTreeSet::new(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    };
    pool.submit(job("running", 62 * 1024)).unwrap();
    pool.admit_next(|_| true).unwrap();
    pool.submit(job("both", 2 * 1024)).unwrap();
    pool.submit(job("cpu", 1024)).unwrap();
    coordinator.state.pool = Some(pool);
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "0");
    assert_eq!(
        host["waiting"][0]["why"],
        "#1 of 2, behind 0 jobs of higher priority; needs 1 CPU; 0 free of 1 general; 0 of 0 TLA CPUs lent; 1 general CPU held by 1 job; needs 2.0 GiB; 1.0 GiB free of 63.0 GiB; memory held by 1 job"
    );
    assert_eq!(
        host["waiting"][1]["why"],
        "#2 of 2, behind 0 jobs of higher priority; needs 1 CPU; 0 free of 1 general; 0 of 0 TLA CPUs lent; 1 general CPU held by 1 job"
    );
    let typed: wrq_api::types::Waiting =
        serde_json::from_value(host["waiting"][0].clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), host["waiting"][0]);
}

#[test]
fn hosts_snapshot_names_the_build_only_on_its_pool_pin() {
    let fixture = crate::http_tests::Fixture::with_state(|coordinator| {
        let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
        pool.submit(wrq_core::PoolJob {
            name: None,
            source: None,
            request: wrq_core::JobRequest {
                id: wrq_core::JobId::new("job-1"),
                kind: wrq_core::JobKind::Container,
                priority: None,
                cpus: Some(1),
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
        coordinator.state.pool = Some(pool);
        coordinator.state.jobs.get_mut("job-1").unwrap().progress = Some(crate::Progress {
            waiting_for: Some("building image (1 m)".into()),
            ..Default::default()
        });
        let snapshot =
            crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "fixture");
        let mut input = coordinator.state.host_view_input();
        input.service_waits = &snapshot.service_waits;
        let pinned = crate::http_views::host(&input, "0");
        let other = crate::http_views::host(&input, "1");
        assert_eq!(pinned["waiting"][0]["why"], "building image (1 m)");
        assert_eq!(other["waiting"][0]["waiting_for"], "pinned to 0");
    });
    drop(fixture);
}

#[test]
fn pool_host_records_explain_pin_and_memory_obstacles_per_host() {
    let fixture = crate::http_tests::Fixture::with_state(|coordinator| {
        let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/arm64"]);
        let host = pool.hosts.get_mut("0").unwrap();
        let memory = host.ledger.config().usable_memory_mib().saturating_sub(500);
        host.ledger
            .submit(wrq_core::JobRequest {
                id: wrq_core::JobId::new("occupying"),
                kind: wrq_core::JobKind::Container,
                priority: None,
                cpus: Some(1),
                memory_mib: Some(memory),
                size: None,
            })
            .unwrap();
        host.ledger.admit_next().unwrap();
        let resume = wrq_core::PoolJob {
            source: None,
            name: None,
            request: wrq_core::JobRequest {
                id: wrq_core::JobId::new("resume"),
                kind: wrq_core::JobKind::Tla,
                priority: None,
                cpus: None,
                memory_mib: None,
                size: Some(wrq_core::Size::Small),
            },
            platforms: None,
            volumes: std::collections::BTreeSet::new(),
            pinned: Some("0".into()),
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            requires_privileged: false,
            ci: false,
        };
        pool.submit(resume).unwrap();
        coordinator.state.pool = Some(pool);
        let host_a = crate::http_views::host(&coordinator.state.host_view_input(), "0");
        assert_eq!(host_a["waiting"][0]["id"], "resume");
        assert_eq!(host_a["waiting"][0]["numbers"]["needs_memory_mib"], 1024);
        assert_eq!(host_a["waiting"][0]["numbers"]["free_memory_mib"], 500);
        assert_eq!(
            host_a["waiting"][0]["why"],
            "#1 of 1, behind 0 jobs of higher priority; needs 1.0 GiB; 0.5 GiB free of 63.0 GiB; memory held by 1 job"
        );
        assert_eq!(
            host_a["waiting"][0]["waiting_for"],
            "memory (1 GiB needed, 0.4 GiB free)"
        );
        let host_b = crate::http_views::host(&coordinator.state.host_view_input(), "1");
        assert_eq!(host_b["waiting"][0]["id"], "resume");
        assert_eq!(host_b["waiting"][0]["waiting_for"], "pinned to 0");
        assert!(host_b["waiting"][0]["numbers"].is_null());
        coordinator
            .state
            .pool
            .as_mut()
            .unwrap()
            .hold_queue(wrq_core::QueueHold {
                since_ms: 75_104_000,
                reason: "deploy".into(),
            });
        let held = crate::http_views::host(&coordinator.state.host_view_input(), "0");
        assert_eq!(
            held["waiting"][0]["why"],
            "queue held since 20:51:44 (deploy)"
        );
    });
    drop(fixture);
}

#[test]
fn http_tla_history_keeps_the_size_selected_from_duration() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3,4,5,6,7]\ngeneral=[8]\n[memory]\ntotal='128GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let mut submit = crate::Request::new("submit");
        submit.submission = Some(crate::coordinator_tests::tla_submission());
        let id = submit.submission.as_ref().unwrap().id.clone();
        coordinator.handle(&submit, 0).unwrap();
        let mut cancel = crate::Request::new("cancel");
        cancel.id = Some(id.clone());
        coordinator.handle(&cancel, 601_000).unwrap();
        // The history holds a complete 600 s run of the job: over the small cap, so medium.
        let mut run = crate::store_tests::run("earlier", "Spec.cfg", 601_000);
        run.key.project = "test".into();
        run.running_ms = 600_000;
        crate::Store::record_run(&mut coordinator.store, &run, &[]).unwrap();
        coordinator.handle(&submit, 601_001).unwrap();
    });
    let id = crate::coordinator_tests::tla_submission().id;
    let (_, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(detail["size"], "medium");
    assert_eq!(detail["cpus"], 8);
    assert_eq!(detail["mem_gib"], 45.0);
    assert_eq!(
        fixture
            .json("POST", &format!("/api/v1/jobs/{id}/cancel"), "")
            .0,
        200
    );
    let (status, history) = fixture.get("/api/v1/history?kind=tla&outcome=cancelled");
    assert_eq!(status, 200);
    assert_eq!(history["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(history["jobs"][0]["cache_id"], id);
    assert_eq!(history["jobs"][0]["size"], "medium");
    assert_eq!(
        fixture.get("/api/v1/history?kind=container").1,
        json!({"total":0, "jobs":[]})
    );
}

#[test]
fn http_legacy_tla_records_fall_back_to_input_and_declaration_sizes() {
    for (declaration, size, expected) in [
        (
            "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']\nsize='small'",
            Some(wrq_core::Size::Medium),
            "medium",
        ),
        (
            "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=[{name='Spec.cfg',size='medium'}]\nsize='big'",
            None,
            "medium",
        ),
        (
            "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']\nsize='medium'",
            None,
            "medium",
        ),
        (
            "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']",
            None,
            "small",
        ),
    ] {
        let fixture = Fixture::with_state(|coordinator| {
            coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3,4,5,6,7]\ngeneral=[8]\n[memory]\ntotal='128GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
            let mut submission = crate::coordinator_tests::tla_submission();
            submission.job_file = declaration.into();
            submission.tla.as_mut().unwrap().size = size;
            let id = submission.id.clone();
            let mut submit = crate::Request::new("submit");
            submit.submission = Some(submission);
            coordinator.handle(&submit, 2000).unwrap();
            let job = coordinator.state.jobs.get_mut(&id).unwrap();
            let mut saved = serde_json::to_value(&*job).unwrap();
            saved.as_object_mut().unwrap().remove("size");
            *job = serde_json::from_value(saved).unwrap();
        });
        let id = crate::coordinator_tests::tla_submission().id;
        let (status, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
        assert_eq!(status, 200);
        assert_eq!(detail["size"], expected);
    }
}

fn running_tla_fixture(
    probe: bool,
    coarse_level: usize,
    keep: usize,
    prior_running_ms: u64,
) -> (Fixture, String) {
    let fixture = Fixture::with_state(running_tla_state(
        probe,
        coarse_level,
        keep,
        prior_running_ms,
    ));
    (fixture, crate::coordinator_tests::tla_submission().id)
}

fn running_tla_state(
    probe: bool,
    coarse_level: usize,
    keep: usize,
    prior_running_ms: u64,
) -> impl FnOnce(&mut crate::Coordinator<crate::SqliteStore>) {
    move |coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::coordinator_tests::tla_submission());
        let id = request.submission.as_ref().unwrap().id.clone();
        coordinator.handle(&request, 0).unwrap();
        let mut series = crate::progress_tests::shrinking_series();
        series[coarse_level].coarse = true;
        series.truncate(keep);
        if prior_running_ms > 0 {
            // A resumed run: the supervisor wrote a resume marker at the earlier attempts' running time.
            series.push(wrq_runner::LevelRecord {
                kind: "resume".into(),
                counts_known: false,
                resumes: 1,
                running_ms: prior_running_ms,
                ..series[0].clone()
            });
        }
        series.push(wrq_runner::LevelRecord {
            kind: "heartbeat".into(),
            counts_known: false,
            ..series[0].clone()
        });
        let facts = probe.then(|| wrq_runner::ExecFacts {
            output_truncated: false,
            exit_status: None,
            signal: None,
            elapsed_ms: 300_000,
            cap_exhausted: true,
            cap_reason: None,
            pause_kind: None,
            simulate_capped: false,
            tla: wrq_runner::TlaFacts {
                probe: Some(wrq_runner::Probe {
                    queue_percent: 45,
                    growth_percent: Some(12),
                    expanding: true,
                }),
                ..wrq_runner::TlaFacts::default()
            },
        });
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.prior_running_ms = prior_running_ms;
        job.attempt = Some(crate::AttemptStatus {
            timeout_ms: None,
            level_series: series,
            level_sequence: 13,
            cpu_history: crate::model::CpuHistory::default(),
            facts,
            host: "fixture".into(),
            started_ms: crate::service::now() - 7000,
            ended_ms: None,
            memory_limit: 1,
            usage: wrq_runner::ResourceUse::default(),
            last_output_ms: None,
            steps: vec![],
            diagnostics: vec![],
            series: vec![],
            frozen: false,
            overload_freeze: None,
            runner_instance: None,
            pause_requested: false,
            oom_reason: None,
            scratch_dir: None,
            log_lines: None,
        });
    }
}

#[test]
fn http_tla_detail_carries_levels_progress_cap_and_probe() {
    let (fixture, id) = running_tla_fixture(true, 0, 12, 0);
    let (status, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(status, 200);
    let tla = &detail["tla"];
    // Only level records with counters: the heartbeat is left out. [running_s, depth, generated, distinct, queue].
    assert_eq!(tla["levels"].as_array().unwrap().len(), 12);
    assert_eq!(
        tla["levels"][0],
        json!([20, 1, 5_600_000, 1_400_000, 950_000, 1_000_000, null, 0.0])
    );
    assert_eq!(tla["progress"]["distinct"], 12_400_000);
    assert_eq!(tla["progress"]["queue"], 400_000);
    assert_eq!(tla["progress"]["estimate"]["state"], "eta");
    assert_eq!(tla["progress"]["estimate"]["confidence"], "firm");
    assert_eq!(tla["estimate_note"], Value::Null);
    assert_eq!(tla["cap_s"], 300);
    // No earlier attempt: the latest level's running time is ahead of this attempt's 7 s.
    assert_eq!(tla["running_s"], 240);
    assert_eq!(tla["resumes"], json!([]));
    assert_eq!(tla["coarse"], false);
    assert_eq!(tla["probe"]["queue_percent"], 45);
    assert_eq!(tla["probe"]["expanding"], true);
}

#[test]
fn http_tla_detail_carries_the_disk_against_the_cap_of_the_size() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n[sizes.small]\ndisk_cap='20GiB'").unwrap());
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::coordinator_tests::tla_submission());
        let id = request.submission.as_ref().unwrap().id.clone();
        coordinator.handle(&request, 0).unwrap();
        coordinator.state.jobs.get_mut(&id).unwrap().size = Some(wrq_core::Size::Small);
        admit_all(coordinator);
        let mut series = crate::progress_tests::shrinking_series();
        series.last_mut().unwrap().resources.disk_bytes = 5 << 30;
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.attempt = Some(crate::AttemptStatus {
            timeout_ms: None,
            level_series: series,
            level_sequence: 12,
            cpu_history: crate::model::CpuHistory::default(),
            facts: None,
            host: "fixture".into(),
            started_ms: crate::service::now() - 7000,
            ended_ms: None,
            memory_limit: 1,
            usage: wrq_runner::ResourceUse::default(),
            last_output_ms: None,
            steps: vec![],
            diagnostics: vec![],
            series: vec![],
            frozen: false,
            overload_freeze: None,
            runner_instance: None,
            pause_requested: false,
            oom_reason: None,
            scratch_dir: None,
            log_lines: None,
        });
    });
    let id = crate::coordinator_tests::tla_submission().id;
    let (_, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(detail["tla"]["disk_gib"], 5.0);
    assert_eq!(detail["tla"]["disk_cap_gib"], 20.0);
    // Without a cap in the host config the panel has no disk figure.
    let (fixture, id) = running_tla_fixture(false, 0, 12, 0);
    let (_, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(detail["tla"]["disk_gib"], Value::Null);
    assert_eq!(detail["tla"]["disk_cap_gib"], Value::Null);
}

#[test]
fn http_tla_detail_flags_coarse_resolution_and_omits_the_block_for_other_kinds() {
    // Check the HTTP detail view directly, without a socket or coordinator poll loop.
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    running_tla_state(false, 0, 2, 0)(&mut coordinator);
    let state = &coordinator.state;
    let view =
        |job: &crate::Job| crate::http_views::job_at(state, job, "fixture", true, 0).unwrap();
    let mut job = state.jobs[&crate::coordinator_tests::tla_submission().id].clone();

    // The flag follows the latest level, not the earlier coarse level or the heartbeat.
    let detail = view(&job);
    assert_eq!(detail["tla"]["coarse"], false);
    assert_eq!(detail["tla"]["probe"], Value::Null);
    assert_eq!(
        detail["tla"]["estimate_note"],
        "no estimate yet: too few levels searched"
    );
    job.attempt.as_mut().unwrap().level_series[1].coarse = true;
    assert_eq!(view(&job)["tla"]["coarse"], true);
    assert!(view(&state.jobs["job-1"]).get("tla").is_none());
}

#[test]
fn http_tla_detail_without_a_series_has_an_empty_panel() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::coordinator_tests::tla_submission());
        coordinator.handle(&request, 0).unwrap();
    });
    let id = crate::coordinator_tests::tla_submission().id;
    let (_, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(detail["tla"]["levels"], json!([]));
    assert_eq!(detail["tla"]["progress"], Value::Null);
    assert_eq!(detail["tla"]["cap_s"], 300);
}

#[test]
fn http_resumed_tla_detail_counts_running_time_across_attempts() {
    // Paused at 300 s, resumed 7 s ago: the cap applies to the 307 s, not to this attempt's 7 s.
    let (fixture, id) = running_tla_fixture(false, 0, 2, 300_000);
    let (_, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(detail["elapsed_s"], 7);
    let running = detail["tla"]["running_s"].as_u64().unwrap();
    assert!((307..=310).contains(&running), "running_s {running}");
    // The resume marker is not a level row; its running seconds are listed for the rate charts.
    assert_eq!(detail["tla"]["resumes"], json!([300]));
    assert_eq!(detail["tla"]["levels"].as_array().unwrap().len(), 2);
}

#[test]
fn a_frozen_job_still_holds_its_memory_in_the_host_record() {
    use wrq_core::{JobId, JobKind, JobRequest};
    let request = |name: &str| JobRequest {
        id: JobId::new(name),
        kind: JobKind::Container,
        priority: None,
        cpus: Some(1),
        memory_mib: Some(256),
        size: None,
    };
    let fixture = Fixture::with_state(|coordinator| {
        let free = |coordinator: &crate::Coordinator<crate::SqliteStore>| {
            crate::http_views::host(&coordinator.state.host_view_input(), "fixture")
        };
        coordinator.state.ledger.withdraw(&JobId::new("job-1"));
        let before = free(coordinator)["free_memory_mib"].as_u64().unwrap();
        coordinator.state.ledger.submit(request("frozen")).unwrap();
        coordinator.state.ledger.admit_all();
        coordinator.state.ledger.freeze(&JobId::new("frozen"));
        let host = free(coordinator);
        assert_eq!(host["free_memory_mib"].as_u64().unwrap(), before - 256);
        assert_eq!(host["running"], serde_json::json!([]));
        assert_eq!(host["frozen"][0]["id"], "frozen");
        assert_eq!(host["frozen"][0]["memory_mib"], 256);
        assert_eq!(host["free_cpus"], json!([]), "pool IDs remain pooled");
        assert_eq!(host["tests_pool"]["used"], 0, "its pool quota is free");
    });
    drop(fixture);
}

/// Three ended container jobs: `job-1` failed with exit 3 at 3000, `job-2` passed at 5000, `job-3` passed at 4000.
fn ended_trio() -> Fixture {
    Fixture::with_state(|coordinator| {
        let first = coordinator.state.jobs.get_mut("job-1").unwrap();
        first.phase = wrq_runner::Phase::Ended;
        first.outcome = Some(wrq_runner::Outcome::Failed(3));
        first.ended_ms = Some(3000);
        let template = first.clone();
        for (id, ended) in [("job-2", 5000), ("job-3", 4000)] {
            let mut job = template.clone();
            job.id = id.into();
            job.outcome = Some(wrq_runner::Outcome::Passed);
            job.ended_ms = Some(ended);
            coordinator.state.jobs.insert(id.into(), job);
        }
    })
}

#[test]
fn http_ended_job_sends_its_exit_code_in_jobs_and_history() {
    let fixture = ended_trio();
    let (_, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(job["exit_code"], 3);
    let (_, passed) = fixture.get("/api/v1/jobs/job-2");
    assert_eq!(passed["exit_code"], Value::Null);
    let (_, jobs) = fixture.get("/api/v1/jobs?outcome=failed");
    assert_eq!(jobs[0]["exit_code"], 3);
    let (_, history) = fixture.get("/api/v1/history?outcome=failed");
    assert_eq!(history["jobs"][0]["exit_code"], 3);
}

#[test]
fn http_history_pages_newest_first_and_sends_the_total() {
    let fixture = ended_trio();
    let ids = |path: &str| -> (Value, Vec<String>) {
        let (status, body) = fixture.get(path);
        assert_eq!(status, 200, "{body}");
        let ids = body["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|job| job["id"].as_str().unwrap().to_owned())
            .collect();
        (body["total"].clone(), ids)
    };
    assert_eq!(
        ids("/api/v1/history"),
        (
            json!(3),
            vec!["job-2", "job-3", "job-1"]
                .into_iter()
                .map(String::from)
                .collect()
        )
    );
    assert_eq!(
        ids("/api/v1/history?limit=2"),
        (json!(3), vec!["job-2".to_owned(), "job-3".to_owned()])
    );
    assert_eq!(
        ids("/api/v1/history?limit=2&offset=2"),
        (json!(3), vec!["job-1".to_owned()])
    );
    assert_eq!(ids("/api/v1/history?limit=2&offset=9"), (json!(3), vec![]));
    assert_eq!(
        ids("/api/v1/history?offset=1"),
        (json!(3), vec!["job-3".to_owned(), "job-1".to_owned()])
    );
    assert_eq!(ids("/api/v1/history?limit=0"), (json!(3), vec![]));
    // The total counts the filtered list, not the page and not every job.
    assert_eq!(
        ids("/api/v1/history?outcome=passed&limit=1"),
        (json!(2), vec!["job-2".to_owned()])
    );
    assert_eq!(fixture.get("/api/v1/history?limit=x").0, 400);
    assert_eq!(fixture.get("/api/v1/history?offset=-1").0, 400);
}

#[test]
fn http_passed_check_against_an_expected_violation_sends_the_expectation_text() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::coordinator_tests::tla_submission());
        let id = request.submission.as_ref().unwrap().id.clone();
        coordinator.handle(&request, 0).unwrap();
        let first = coordinator.state.jobs[&id].clone();
        for (copy, expectation, outcome) in [
            (
                "pass",
                wrq_core::Expectation::Pass,
                wrq_runner::Outcome::Passed,
            ),
            (
                "safe",
                wrq_core::Expectation::Fail("Safety".into()),
                wrq_runner::Outcome::Passed,
            ),
            (
                "dead",
                wrq_core::Expectation::Fail("deadlock".into()),
                wrq_runner::Outcome::Passed,
            ),
            (
                "miss",
                wrq_core::Expectation::Fail("Safety".into()),
                wrq_runner::Outcome::Unexpected,
            ),
        ] {
            let mut job = first.clone();
            job.id = copy.into();
            job.expectation = Some(expectation);
            job.phase = wrq_runner::Phase::Ended;
            job.outcome = Some(outcome);
            coordinator.state.jobs.insert(copy.into(), job);
        }
        coordinator.state.jobs.get_mut(&id).unwrap().expectation = None;
        for (copy, must_fail, property) in [
            ("quint", "Safe", "q_inv_Safe"),
            ("quint-temporal", "Live", "q_temporalProps"),
        ] {
            let mut job = first.clone();
            job.id = copy.into();
            job.name = "q".into();
            job.job_file = format!(
                "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']\ntemporal='Live'\nmust_fail='{must_fail}'"
            );
            job.expectation = Some(wrq_core::Expectation::Fail(property.into()));
            job.phase = wrq_runner::Phase::Ended;
            job.outcome = Some(wrq_runner::Outcome::Passed);
            coordinator.state.jobs.insert(copy.into(), job);
        }
    });
    let expected = |id: &str| fixture.get(&format!("/api/v1/jobs/{id}")).1["expected"].clone();
    assert_eq!(expected("safe"), "Safety is violated");
    assert_eq!(expected("dead"), "a deadlock is reached");
    assert_eq!(expected("pass"), Value::Null);
    assert_eq!(expected("miss"), Value::Null);
    // A Quint job names the property its job file declared, not the checker's generated `q_inv_` name.
    assert_eq!(expected("quint"), "Safe is violated");
    assert_eq!(expected("quint-temporal"), "Live is violated");
    let id = crate::coordinator_tests::tla_submission().id;
    assert_eq!(expected(&id), Value::Null);
    let (_, history) = fixture.get("/api/v1/history?outcome=passed");
    assert_eq!(history["total"], 5);
}

#[test]
fn a_quint_job_page_reads_its_size_from_the_hosts_ledger_like_a_tla_job() {
    let model = |declaration: &str| {
        let declaration = declaration.to_string();
        let fixture = Fixture::with_state(move |coordinator| {
            coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
            let job = coordinator.state.jobs.get_mut("job-1").unwrap();
            job.name = "m".into();
            job.job_file = declaration;
            job.host = Some("0".into());
            job.size = Some(wrq_core::Size::Small);
            job.tla = Some(wrq_core::TlaInput {
                configuration: "x".into(),
                size: None,
                identity: "test".into(),
            });
        });
        let (status, detail) = fixture.get("/api/v1/jobs/job-1");
        assert_eq!(status, 200, "{detail}");
        detail
    };
    let tla = model("[jobs.m]\nkind='tla'\nspec='Spec'\ncfgs=['x']");
    let quint = model(
        "[jobs.m]\nkind='quint'\nmodel='x.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']",
    );
    // The pool host's small size is one CPU and 1 GiB, whichever kind the job is.
    assert_eq!(
        (tla["cpus"].clone(), tla["mem_gib"].clone()),
        (json!(1), json!(1.0))
    );
    for key in ["cpus", "mem_gib", "size", "priority"] {
        assert_eq!(quint[key], tla[key], "{key}");
    }
    assert_eq!(quint["tla"]["cap_s"], tla["tla"]["cap_s"]);
    assert_eq!(
        quint["tla"]
            .as_object()
            .map(|o| o.keys().cloned().collect::<Vec<_>>()),
        tla["tla"]
            .as_object()
            .map(|o| o.keys().cloned().collect::<Vec<_>>())
    );
}

#[test]
fn http_capped_container_job_shows_the_cap_in_words() {
    for shared in [false, true] {
        let fixture = Fixture::with_state(|coordinator| {
            let general = if shared { "[1,2]" } else { "[]" };
            let config = wrq_core::HostConfig::parse(&format!("exclusive_container_memory_cap_mib=65536\n[cpus]\ntla=[0]\ngeneral={general}\n[memory]\ntotal='65GiB'\nreserve='1GiB'\n[container]\nmemory_cap='8GiB'\nmay_borrow_tla=true\nborrow_tla_max_cpus=1")).unwrap();
            coordinator.state.ledger.reload(config);
            let job = coordinator.state.jobs.get_mut("job-1").unwrap();
            if !shared {
                assert!(coordinator
                    .state
                    .ledger
                    .withdraw(&wrq_core::JobId::new("job-1")));
                coordinator
                    .state
                    .ledger
                    .submit(wrq_core::JobRequest {
                        id: wrq_core::JobId::new("job-1"),
                        kind: wrq_core::JobKind::Container,
                        priority: None,
                        cpus: Some(1),
                        memory_mib: Some(96 * 1024),
                        size: None,
                    })
                    .unwrap();
            }
            job.job_file = job.job_file.replace("128MiB", "96GiB");
        });
        let (status, job) = fixture.get("/api/v1/jobs/job-1");
        assert_eq!(status, 200);
        let (quota, note) = if shared {
            (8.0, "declared 96 GiB, capped to 8 GiB (container cap)")
        } else {
            (
                64.0,
                "declared 96 GiB, capped to 64 GiB (exclusive-CPU cap)",
            )
        };
        assert_eq!(job["mem_gib"], quota);
        assert_eq!(job["memory_note"], note);
        let (_, jobs) = fixture.get("/api/v1/jobs");
        assert_eq!(jobs[0]["memory_note"], note);
    }
}

#[test]
fn http_jobs_show_the_tmpfs_total_before_and_after_admission() {
    for (pooled, admitted, observed) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, true, true),
    ] {
        let fixture = Fixture::with_state(|coordinator| {
            coordinator.state.ledger.reload(big_config(70, "2h"));
            if pooled {
                coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
            }
            let submission = crate::fixtures::container_submission_with_compose(
                "tmpfs",
                "services:\n  job:\n    depends_on: [db]\n    tmpfs: ['/target:size=256m']\n  db:\n    tmpfs: ['/data:size=1g']\n",
            ).unwrap();
            coordinator.submit(&submission, 0).unwrap();
            if admitted {
                coordinator
                    .state
                    .ledger
                    .withdraw(&wrq_core::JobId::new("job-1"));
                admit_all(coordinator);
            }
            if observed {
                let mut attempt = crate::level_facts_tests::attempt_after("tmpfs", 0, &[]);
                attempt.memory_limit = 1408 << 20;
                coordinator.state.jobs.get_mut("tmpfs").unwrap().attempt = Some((&attempt).into());
            }
            let job = &coordinator.state.jobs["tmpfs"];
            let view = crate::http_views::job(&coordinator.state, job, "fixture", false).unwrap();
            assert_eq!(view["mem_gib"], 1.375, "direct view, admitted={admitted}");
        });
        let (status, job) = fixture.get("/api/v1/jobs/tmpfs");
        assert_eq!(status, 200);
        assert_eq!(job["mem_gib"], 1.375, "compact detail, admitted={admitted}");
        let (status, jobs) = fixture.get("/api/v1/jobs");
        assert_eq!(status, 200);
        let job = jobs
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"] == "tmpfs")
            .unwrap();
        assert_eq!(job["mem_gib"], 1.375, "compact list, admitted={admitted}");
    }
}

#[test]
fn http_detail_carries_why_the_containers_together_passed_the_memory_quota() {
    let reason = "the job passed its memory quota of 8 GiB (largest: `db`, 5 GiB)";
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.attempt = Some(
            serde_json::from_value(json!({
                "host":"fixture", "started_ms":1000, "ended_ms":null, "memory_limit":0,
                "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
                "last_output_ms":1000,"steps":[],"diagnostics":[], "oom_reason":reason
            }))
            .unwrap(),
        );
    });
    assert_eq!(fixture.get("/api/v1/jobs/job-1").1["oom_reason"], reason);
    let plain = Fixture::with_state(|_| {});
    assert_eq!(plain.get("/api/v1/jobs/job-1").1["oom_reason"], Value::Null);
}

#[test]
fn http_container_job_within_the_cap_has_no_note() {
    let fixture = Fixture::with_state(|_| {});
    let (_, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(job["mem_gib"], 0.125);
    assert_eq!(job["memory_note"], Value::Null);
}

fn big_config(memory_gib: u32, time_cap: &str) -> wrq_core::HostConfig {
    wrq_core::HostConfig::parse(&format!("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='128GiB'\nreserve='8GiB'\n[sizes.big]\ncpus=4\nmemory='{memory_gib}GiB'\ntime_cap='{time_cap}'\n[tla]\ntlx_rev='abc'")).unwrap()
}

/// Admit every waiting job the way the tick does: it holds the CPUs and memory the ledger gave it.
fn admit_all(coordinator: &mut crate::Coordinator<crate::SqliteStore>) {
    for admission in coordinator.state.ledger.admit_all() {
        let job = coordinator
            .state
            .jobs
            .get_mut(&admission.id.to_string())
            .unwrap();
        job.phase = wrq_runner::Phase::Running;
        let size = job
            .size
            .map(|size| coordinator.state.ledger.config().size(size));
        job.record_admission(
            &admission,
            size.map(|size| size.time_cap_secs),
            size.and_then(|size| size.disk_cap_mib),
        );
    }
}

/// A big model check submitted while big is 80 GiB with a 3 h cap; `wrq reload` then lowers big to
/// 70 GiB and 2 h. With `admit` the check was admitted before the reload, and the container job
/// `job-1` with it. `configure` then changes the state, given the check's id.
fn big_check_after_a_reload(
    admit: bool,
    configure: impl FnOnce(&mut crate::Coordinator<crate::SqliteStore>, &str),
) -> (Fixture, String) {
    let mut submission = crate::coordinator_tests::tla_submission();
    submission.tla.as_mut().unwrap().size = Some(wrq_core::Size::Big);
    let id = submission.id.clone();
    let check = id.clone();
    let fixture = Fixture::with_state(move |coordinator| {
        coordinator.state.ledger.reload(big_config(80, "3h"));
        let mut request = crate::Request::new("submit");
        request.submission = Some(submission);
        coordinator.handle(&request, 0).unwrap();
        if admit {
            admit_all(coordinator);
        }
        coordinator.state.ledger.reload(big_config(70, "2h"));
        configure(coordinator, &check);
    });
    (fixture, id)
}

fn with_attempt(job: &mut crate::Job) {
    job.attempt = Some(
        serde_json::from_value(json!({
            "host":"fixture", "started_ms":1000, "ended_ms":null, "memory_limit":0,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_ms":1000,"steps":[],"diagnostics":[]
        }))
        .unwrap(),
    );
}

#[test]
fn a_running_check_shows_the_values_it_was_admitted_with_after_its_size_is_lowered() {
    let (fixture, id) = big_check_after_a_reload(true, |_, _| {});
    let (status, job) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(status, 200, "{job}");
    assert_eq!(job["size"], "big");
    assert_eq!(job["cpus"], 4);
    assert_eq!(job["mem_gib"], 80.0);
    assert_eq!(job["cap_s"], 3 * 3600);
    assert_eq!(job["tla"]["cap_s"], 3 * 3600);
    assert_eq!(job["memory_note"], Value::Null);
    let (_, jobs) = fixture.get("/api/v1/jobs");
    let listed = jobs.as_array().unwrap().iter().find(|job| job["id"] == id);
    assert_eq!(listed.unwrap()["mem_gib"], 80.0);
}

#[test]
fn a_check_shows_the_enforced_cap_when_it_differs_from_its_size() {
    for (timeout, expected, paused) in [
        ("1h", json!(3600), false),
        ("1h", json!(3600), true),
        ("5m", Value::Null, true),
    ] {
        let mut submission = crate::coordinator_tests::quint_submission();
        submission
            .job_file
            .push_str(&format!("\ntimeout='{timeout}'"));
        submission.tla.as_mut().unwrap().size = Some(wrq_core::Size::Big);
        let id = submission.id.clone();
        let fixture = Fixture::with_state(move |coordinator| {
            coordinator.state.ledger.reload(big_config(80, "5m"));
            let mut request = crate::Request::new("submit");
            request.submission = Some(submission.clone());
            coordinator.handle(&request, 0).unwrap();
            admit_all(coordinator);
            let admission = coordinator
                .state
                .ledger
                .running()
                .iter()
                .find(|a| a.id.to_string() == submission.id)
                .unwrap();
            let file = wrq_core::JobFile::parse(&submission.job_file).unwrap();
            let expansion = wrq_runner::expand_quint(
                &submission.name,
                file.quint(&submission.name).unwrap().unwrap(),
                submission.tla.as_ref().unwrap(),
                admission,
                coordinator.state.ledger.config().size(wrq_core::Size::Big),
            )
            .unwrap();
            let mut attempt = crate::level_facts_tests::attempt_after(&submission.id, 0, &[]);
            attempt.timeout_ms = expansion.exec.cap_secs * 1000;
            coordinator
                .observed(&submission.id, Ok(attempt), false)
                .unwrap();
            if paused {
                let job = coordinator.state.jobs.get_mut(&submission.id).unwrap();
                job.phase = wrq_runner::Phase::Paused;
                job.outcome = Some(wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
                    wrq_runner::PauseKind::Cap,
                    "cap",
                )));
            }
        });
        let (_, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
        assert_eq!(detail["cap_s"], 300);
        assert_eq!(detail["enforced_cap_s"], expected);
        let cap = if timeout == "1h" { 3600 } else { 300 };
        assert_eq!(detail["tla"]["cap_s"], cap);
        if paused {
            assert_eq!(detail["pause"]["tla"]["cap_s"], cap);
        }
        let (_, jobs) = fixture.get("/api/v1/jobs");
        let job = jobs
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"] == id)
            .unwrap();
        assert_eq!(job["cap_s"], 300);
        assert_eq!(job["enforced_cap_s"], expected);
        if paused {
            assert_eq!(job["pause"]["tla"]["cap_s"], cap);
        }
        let mut old = job.clone();
        old.as_object_mut().unwrap().remove("enforced_cap_s");
        let _: crate::http_views::CommonListRecord = serde_json::from_value(old).unwrap();
    }
}

#[test]
fn a_queued_check_shows_the_current_size_marked_if_started_now() {
    let (fixture, id) = big_check_after_a_reload(false, |_, _| {});
    let (_, job) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(job["state"], "queued");
    assert_eq!(job["cpus"], 4);
    assert_eq!(job["mem_gib"], 70.0);
    assert_eq!(job["cap_s"], 2 * 3600);
    assert_eq!(job["memory_note"], "if started now");
}

#[test]
fn a_record_without_admitted_values_falls_back_to_the_config_and_says_so() {
    let (fixture, id) = big_check_after_a_reload(true, |coordinator, id| {
        let job = coordinator.state.jobs.get_mut(id).unwrap();
        job.admitted = None;
        with_attempt(job);
    });
    let (_, job) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(job["state"], "running");
    assert_eq!(job["mem_gib"], 70.0);
    assert_eq!(job["cap_s"], 2 * 3600);
    assert_eq!(
        job["memory_note"],
        "not recorded at admission; shown from the current config"
    );
}

#[test]
fn the_history_and_stats_rows_show_the_admitted_value() {
    let (fixture, id) = big_check_after_a_reload(true, |coordinator, id| {
        let job = coordinator.state.jobs.get_mut(id).unwrap();
        with_attempt(job);
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
        job.ended_ms = Some(5000);
        let job = &coordinator.state.jobs[id];
        let finished = crate::stats::Finished::of(&coordinator.state, job, "fixture")
            .unwrap()
            .unwrap();
        assert!((finished.declared_gib - 80.0).abs() < 1e-9);
        assert_eq!(finished.cpus, 4);
        assert_eq!(finished.cap_s, Some(3 * 3600));
    });
    let (_, history) = fixture.get("/api/v1/history?kind=tla");
    let row = &history["jobs"][0];
    assert_eq!(row["id"], id);
    assert_eq!(row["mem_gib"], 80.0);
    assert_eq!(row["cap_s"], 3 * 3600);
}

#[test]
fn the_shown_memory_of_the_running_jobs_and_the_free_memory_add_up_after_a_size_is_lowered() {
    let (fixture, _) = big_check_after_a_reload(true, |coordinator, _| {
        let host = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
        assert_eq!(host["running"].as_array().unwrap().len(), 2, "{host}");
    });
    let (_, jobs) = fixture.get("/api/v1/jobs");
    let shown: f64 = jobs
        .as_array()
        .unwrap()
        .iter()
        .filter(|job| job["state"] == "running")
        .map(|job| job["mem_gib"].as_f64().unwrap())
        .sum();
    let (_, hosts) = fixture.get("/api/v1/hosts");
    let free = hosts[0]["free_memory_mib"].as_f64().unwrap() / 1024.0;
    // 128 GiB less the 8 GiB reserve is usable, whatever the sizes are now.
    assert!((shown + free - 120.0).abs() < 1e-6, "{shown} + {free}");
}

/// TLC recovers only with the threads that wrote its checkpoint: the page shows the engine's
/// workers against the CPUs the job holds, so a resumed job running fewer workers than CPUs shows.
#[test]
fn a_model_check_shows_its_workers_against_its_cpus() {
    const TLC: &str = "[jobs.model]\nkind='tla'\nspec='Spec'\nengine='tlc'\ncfgs=['Spec.cfg']";
    let checkpoint = |cpus| wrq_runner::Checkpoint {
        attempt: "a".into(),
        recovery: wrq_runner::Recovery {
            cpus,
            fingerprint: Some(55),
        },
    };
    // Running on 4 CPUs from a checkpoint a 2-thread run wrote, before the ledger held its CPUs.
    let (fixture, id) = big_check_after_a_reload(true, |coordinator, id| {
        let job = coordinator.state.jobs.get_mut(id).unwrap();
        job.job_file = TLC.into();
        job.checkpoint = Some(checkpoint(2));
    });
    let (_, job) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(
        (job["workers"].clone(), job["cpus"].clone()),
        (json!(2), json!(4))
    );
    assert_eq!(job["checkpoint_workers"], 2);
    // Queued again by a resume: it waits for the checkpoint's CPUs, not big's.
    let (fixture, id) = big_check_after_a_reload(false, |coordinator, id| {
        let job = coordinator.state.jobs.get_mut(id).unwrap();
        job.job_file = TLC.into();
        job.checkpoint = Some(checkpoint(2));
        job.resume = Some(crate::Resume::default());
    });
    let (_, job) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(job["state"], "queued");
    assert_eq!(
        (job["workers"].clone(), job["cpus"].clone()),
        (json!(2), json!(2))
    );
    // tlx takes any thread count: a resumed tlx run has one worker per CPU it holds.
    let (fixture, id) = big_check_after_a_reload(true, |coordinator, id| {
        coordinator.state.jobs.get_mut(id).unwrap().checkpoint = Some(checkpoint(2));
    });
    let (_, job) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(
        (job["workers"].clone(), job["cpus"].clone()),
        (json!(4), json!(4))
    );
    assert_eq!(job["checkpoint_workers"], Value::Null);
    // A container job has no engine, so no workers.
    let (_, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(job.get("workers"), None);
}

#[test]
fn http_tla_detail_names_the_run_and_carries_level_size_memory_and_disk() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        crate::progress_tests::running_tla(coordinator);
        let id = crate::coordinator_tests::tla_submission().id;
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        let attempt = job.attempt.as_mut().unwrap();
        attempt.level_series[1].resources.memory_current = Some(2 << 30);
        attempt.level_series[1].resources.disk_bytes = 3 << 30;
        attempt.level_series[2].resources.memory_peak = Some(1 << 30);
    });
    let id = crate::coordinator_tests::tla_submission().id;
    let tla = &fixture.get(&format!("/api/v1/jobs/{id}")).1["tla"];
    // [running_s, depth, generated, distinct, queue, size, memory GiB or null, disk GiB].
    assert_eq!(
        tla["levels"][1],
        json!([40, 2, 9_600_000, 2_400_000, 900_000, 1_000_000, 2.0, 3.0])
    );
    assert_eq!(tla["levels"][2][6], 1.0); // no current memory: the peak
    assert_eq!(tla["levels"][0][6], Value::Null);
    let run = &tla["run"];
    assert_eq!(run["configuration"], "Spec.cfg");
    assert!(run["id"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(run["spec_hash"].is_string() && run["config_hash"].is_string());
}

#[test]
fn http_comparison_route_compares_a_running_job_with_its_earlier_runs() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let (_, template) = crate::progress_runs_tests::running(coordinator);
        let series = crate::progress_runs_tests::levels(20, 10_000);
        crate::progress_runs_tests::record(coordinator, &template, "old", 100, 200_000, &series);
    });
    let id = crate::coordinator_tests::tla_submission().id;
    let (status, answer) = fixture.get(&format!("/api/v1/jobs/{id}/comparison"));
    assert_eq!(status, 200);
    let comparison = &answer["comparison"];
    assert_eq!(comparison["depth"], 12);
    assert_eq!(comparison["previous"]["running_ms"], 120_000);
    assert_eq!(comparison["previous"]["percent"], 100);
    assert_eq!(comparison["estimate"]["state"], "eta");
    assert_eq!(comparison["estimate"]["runs"], 1);
    assert_eq!(
        answer["text"],
        "level 12, 4m00s (prev 2m00s, +100%), est 3m from 1 run"
    );
    // Any other job, and an unknown one, have none.
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/comparison").1,
        json!({"comparison": null, "text": null})
    );
    assert_eq!(fixture.get("/api/v1/jobs/nope/comparison").0, 404);
}

// Saved configurations can still carry the former admission modes.
fn two_cpu_pool_config() -> wrq_core::HostConfig {
    wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap()
}

/// A fixture whose host has a tests pool of its two general CPUs, with `job-1` (1 CPU) admitted in it.
fn pool_fixture() -> crate::http_tests::Fixture {
    crate::http_tests::Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(two_cpu_pool_config());
        admit_all(coordinator);
    })
}

#[test]
fn job_detail_and_status_expose_lent_pool_allocation_and_move() {
    let fixture = crate::http_tests::Fixture::with_state(|coordinator| {
        admit_all(coordinator);
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        let admitted = job.admitted.as_mut().unwrap();
        admitted.pool_lent = true;
        admitted.pool_size = Some(2);
        job.lent_move = Some(crate::model::LentMove {
            at_ms: 12345,
            cpu_ids: vec![4, 5],
        });
    });
    let moved = json!({"at_ms": 12345, "cpu_ids": [4, 5]});
    let (_, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(job["pool_lent"], true);
    assert_eq!(job["lent_placement"], "pending");
    assert_eq!(job["lent_move"], moved);
    let (status, reply) = fixture.get("/api/v1/client/status?id=job-1");
    assert_eq!(status, 200);
    assert_eq!(reply["jobs"][0]["admitted"]["pool_lent"], true);
    assert_eq!(reply["jobs"][0]["lent_placement"], "pending");
    assert_eq!(reply["jobs"][0]["lent_move"], moved);
}

#[test]
fn pool_views_decode_with_pre_cut_clients() {
    // Projections of the generated types before !1579 (9d4bbc9a^): preserve
    // the distinction between required `mode` and optional `pool_mode`.
    #[derive(serde::Deserialize)]
    struct OldPoolView {
        size: u64,
        mode: String,
    }
    #[derive(serde::Deserialize)]
    struct OldPoolShare {
        cpus: u32,
        mode: String,
    }
    #[derive(serde::Deserialize)]
    struct OldAdmission {
        tests_pool: Option<OldPoolShare>,
    }
    #[derive(serde::Deserialize)]
    struct OldHost {
        tests_pool: Option<OldPoolView>,
        running: Vec<OldAdmission>,
    }
    #[derive(serde::Deserialize)]
    struct OldPoolConfig {
        cpus: Vec<u32>,
        mode: String,
    }
    #[derive(Debug, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum OldPoolMode {
        Shares,
        Limit,
    }
    #[derive(serde::Deserialize)]
    struct OldAdmitted {
        cpus: u32,
        #[serde(deserialize_with = "serde::Deserialize::deserialize")]
        pool_size: Option<u32>,
        pool_mode: Option<OldPoolMode>,
    }
    let fixture = pool_fixture();
    let (status, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    let (status, reply) = fixture.get("/api/v1/client/status?id=job-1");
    assert_eq!(status, 200);
    for allocation in [job, reply["jobs"][0]["admitted"].clone()] {
        let old: OldAdmitted = serde_json::from_value(allocation).unwrap();
        assert_eq!((old.cpus, old.pool_size), (1, Some(2)));
        assert!(old.pool_mode.is_none());
    }
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    let hosts: Vec<OldHost> = serde_json::from_value(hosts).unwrap();
    let host = &hosts[0];
    let pool = host.tests_pool.as_ref().unwrap();
    assert_eq!((pool.size, pool.mode.as_str()), (2, "limit"));
    let share = host.running[0].tests_pool.as_ref().unwrap();
    assert_eq!((share.cpus, share.mode.as_str()), (1, "limit"));
    let (status, config) = fixture.get("/api/v1/config");
    assert_eq!(status, 200);
    let pool: OldPoolConfig =
        serde_json::from_value(config["config"]["tests_pool"].clone()).unwrap();
    assert_eq!((pool.cpus, pool.mode.as_str()), (vec![0, 1], "limit"));
}

#[test]
fn frozen_pool_admission_keeps_the_legacy_mode() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(two_cpu_pool_config());
        admit_all(coordinator);
        assert!(coordinator
            .state
            .ledger
            .freeze(&wrq_core::JobId::new("job-1")));
    });
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    let share = &hosts[0]["frozen"][0]["tests_pool"];
    assert_eq!(share["cpus"], 1);
    assert_eq!(share["mode"], "limit");
    serde_json::from_value::<Vec<wrq_api::types::Host>>(hosts).unwrap();
}

#[test]
fn a_job_in_the_tests_pool_shows_the_pool_size_and_no_cpu_ids() {
    let fixture = pool_fixture();
    let (_, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(job["cpu_ids"], json!([]));
    assert_eq!(job["cpus"], 1);
    assert_eq!(job["pool_size"], 2);
    let (_, listed) = fixture.get("/api/v1/jobs");
    assert_eq!(listed[0]["pool_size"], 2);
    // A job that holds ids of its own has no pool size.
    let (_, queued) = crate::http_tests::Fixture::with_state(|_| {}).get("/api/v1/jobs/job-1");
    assert_eq!(queued["pool_size"], Value::Null);
    assert!(queued.get("pool_mode").is_none());
}

#[test]
fn reopening_a_pool_job_keeps_its_quota_private_marker_and_public_size() {
    use crate::{Coordinator, SqliteStore, Store};

    for pooled_hosts in [false, true] {
        let fixture = Fixture::with_state(|coordinator| {
            let config = two_cpu_pool_config;
            coordinator.state.ledger.reload(config());
            admit_all(coordinator);
            if pooled_hosts {
                let job = coordinator.state.jobs.get_mut("job-1").unwrap();
                let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
                pool.hosts.get_mut("1").unwrap().ledger = coordinator.state.ledger.clone();
                job.host = Some("1".into());
                coordinator.state.pool = Some(pool);
                coordinator.state.ledger = wrq_core::Ledger::new(config());
            }
            let root = coordinator.root.clone();
            let mut store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
            let admission = if let Some(pool) = &coordinator.state.pool {
                &pool.hosts["1"].ledger.running()[0]
            } else {
                &coordinator.state.ledger.running()[0]
            };
            let wire = crate::runner_transport::RunnerRequest::new("runner-start", "job-1");
            let mut wire = wire;
            wire.admission = Some(admission.clone());
            let encoded = serde_json::to_value(wire).unwrap();
            assert_eq!(encoded["admission"]["tests_pool"]["mode"], "limit");
            store.save(&coordinator.state).unwrap();
            *coordinator = if pooled_hosts {
                let mut configured =
                    crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
                for host in configured.hosts.values_mut() {
                    host.ledger.reload(config());
                }
                Coordinator::open_pool(store, root, configured, 120_000).unwrap()
            } else {
                Coordinator::open(store, root, config(), 120_000).unwrap()
            };
        });
        let (status, listed) = fixture.get("/api/v1/jobs");
        assert_eq!(status, 200);
        assert_eq!(listed[0]["pool_size"], 2);
        assert!(listed[0].get("pool_mode").is_none());
        assert_eq!(listed[0]["cpus"], 1);
        let (status, reply) = fixture.get("/api/v1/client/status?id=job-1");
        assert_eq!(status, 200);
        assert_eq!(reply["jobs"][0]["admitted"]["pool_size"], 2);
        assert!(reply["jobs"][0]["admitted"].get("pool_mode").is_none());
        assert_eq!(reply["jobs"][0]["admitted"]["cpus"], 1);
    }
}

#[test]
fn host_separates_lent_borrowers_from_the_tests_pool() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[8,9,10,11]\ngeneral=[0,1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n").unwrap());
        for id in ["job-2", "job-3"] {
            crate::fixtures::submit(
                coordinator,
                crate::fixtures::container_submission(id).unwrap(),
                2000,
            )
            .unwrap();
        }
        coordinator.state.ledger.admit_all();
    });
    let (_, hosts) = fixture.get("/api/v1/hosts");
    let host = &hosts[0];
    assert_eq!(
        host["lent_pool"],
        json!({"cpus":[8,9,10,11], "size":4, "used":1, "jobs":[{"id":"job-3", "cpus":1}], "load":null, "mode":"limit"})
    );
    assert_eq!(host["free_cpus"], json!([]));
    assert_eq!(host["tests_pool"]["used"], 2);
    assert_eq!(host["tests_pool"]["jobs"].as_array().unwrap().len(), 2);
}

#[test]
fn hosts_report_only_the_load_of_its_pool_cpus() {
    let fixture = Fixture::with_state(|coordinator| {
        let ledger = &mut coordinator.state.ledger;
        ledger.reload(wrq_core::HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[8,9]\ngeneral=[0,1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n").unwrap());
        ledger.cpu_loads = Some((
            crate::service::now(),
            [
                (0, [20.0, 30.0]),
                (1, [60.0, 70.0]),
                (8, [10.0, 5.0]),
                (99, [100.0, 100.0]),
            ]
            .into(),
        ));
        let snapshot = crate::allocation_snapshot::capture(
            &coordinator.state,
            "fixture",
            crate::service::now(),
        );
        let loads = snapshot[0].host.pool_loads.as_ref().unwrap();
        assert_eq!(loads.tests.unwrap().avg10.to_bits(), 40.0_f64.to_bits());
        assert_eq!(loads.lent, None);
        assert_eq!(
            coordinator
                .state
                .ledger
                .pool_load(&[0, 1], crate::service::now() + 6_000),
            None
        );
    });
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    assert_eq!(
        hosts[0]["tests_pool"]["load"],
        json!({"avg10":40.0,"avg60":50.0,"max_cpu_avg10":60.0})
    );
    assert_eq!(hosts[0]["lent_pool"]["load"], Value::Null);
    serde_json::from_value::<Vec<wrq_api::types::Host>>(hosts).unwrap();
}

#[test]
fn the_host_record_shows_the_tests_pool_as_one_block_with_its_jobs() {
    let (_, hosts) = pool_fixture().get("/api/v1/hosts");
    assert_eq!(
        hosts[0]["tests_pool"],
        json!({"cpus":[0, 1], "size":2, "used":1, "jobs":[{"id":"job-1", "cpus":1}], "load":null, "mode":"limit"})
    );
    // The pool's CPUs are held by no job one by one, but they are not free ids either: what is free
    // in the pool is `size - used`.
    assert_eq!(hosts[0]["free_cpus"], json!([]));
    assert!(hosts[0]["cpus"]
        .as_array()
        .unwrap()
        .iter()
        .all(|cpu| cpu["job"].is_null()));
    let (_, plain) = crate::http_tests::Fixture::with_state(|_| {}).get("/api/v1/hosts");
    assert_eq!(
        plain[0]["tests_pool"],
        json!({"cpus":[0, 1], "size":2, "used":0, "jobs":[], "load":null, "mode":"limit"})
    );
}

#[test]
fn running_jobs_report_elapsed_time_from_admitted_ms_before_attempt_starts() {
    let now = crate::service::now();
    let mut model_id = String::new();
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(
            wrq_core::HostConfig::parse(
                "[cpus]\ntla=[0,1,2,3]\ngeneral=[4,5]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'",
            )
            .unwrap(),
        );
        let container = coordinator.state.jobs.get_mut("job-1").unwrap();
        container.phase = wrq_runner::Phase::Running;
        container.attempt = None;
        container.admitted_ms = Some(now.saturating_sub(45_000));

        let tla_sub = crate::coordinator_tests::tla_submission();
        model_id = tla_sub.id.clone();
        coordinator
            .submit(&tla_sub, now.saturating_sub(100_000))
            .unwrap();
        let model = coordinator.state.jobs.get_mut(&model_id).unwrap();
        model.phase = wrq_runner::Phase::Running;
        model.attempt = None;
        model.admitted_ms = Some(now.saturating_sub(90_000));
    });

    let (status, list) = fixture.get("/api/v1/jobs");
    assert_eq!(status, 200);
    let rows = list.as_array().unwrap();
    let c_row = rows.iter().find(|r| r["id"] == "job-1").unwrap();
    let m_row = rows.iter().find(|r| r["id"] == model_id).unwrap();
    let c_elapsed = c_row["elapsed_s"].as_u64().unwrap();
    let m_elapsed = m_row["elapsed_s"].as_u64().unwrap();
    assert!(
        (45..=50).contains(&c_elapsed),
        "container elapsed_s={c_elapsed}"
    );
    assert!(
        (90..=95).contains(&m_elapsed),
        "model elapsed_s={m_elapsed}"
    );

    let (status, m_detail) = fixture.get(&format!("/api/v1/jobs/{model_id}"));
    assert_eq!(status, 200);
    let m_running = m_detail["tla"]["running_s"].as_u64().unwrap();
    assert!(
        (90..=95).contains(&m_running),
        "model tla.running_s={m_running}"
    );

    // Once the container attempt starts with started_ms > 0, active_times switches to it.
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.phase = wrq_runner::Phase::Running;
    job.admitted_ms = Some(now.saturating_sub(60_000));
    job.attempt = Some(
        serde_json::from_value(json!({
            "host":"fixture", "started_ms":0, "ended_ms":null, "memory_limit":0,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_ms":null, "steps":[], "diagnostics":[]
        }))
        .unwrap(),
    );
    assert_eq!(job.active_times(), Some((now.saturating_sub(60_000), None)));
    job.attempt.as_mut().unwrap().started_ms = now.saturating_sub(10_000);
    assert_eq!(job.active_times(), Some((now.saturating_sub(10_000), None)));
}
