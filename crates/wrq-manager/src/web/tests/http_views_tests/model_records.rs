#[test]
fn http_tla_history_keeps_the_size_selected_from_duration() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3,4,5,6,7]\ngeneral=[8]\n[memory]\ntotal='128GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let mut submit = crate::Request::new("submit");
        submit.submission = Some(crate::manager_tests::tla_submission());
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
    let id = crate::manager_tests::tla_submission().id;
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
            let mut submission = crate::manager_tests::tla_submission();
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
        let id = crate::manager_tests::tla_submission().id;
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
    (fixture, crate::manager_tests::tla_submission().id)
}

fn running_tla_state(
    probe: bool,
    coarse_level: usize,
    keep: usize,
    prior_running_ms: u64,
) -> impl FnOnce(&mut crate::Manager<crate::SqliteStore>) {
    move |coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::manager_tests::tla_submission());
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
            last_output_at: None,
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
        request.submission = Some(crate::manager_tests::tla_submission());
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
            last_output_at: None,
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
    let id = crate::manager_tests::tla_submission().id;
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
    let mut job = state.jobs[&crate::manager_tests::tla_submission().id].clone();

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
        request.submission = Some(crate::manager_tests::tla_submission());
        coordinator.handle(&request, 0).unwrap();
    });
    let id = crate::manager_tests::tla_submission().id;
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
        let free = |coordinator: &crate::Manager<crate::SqliteStore>| {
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

// r[verify api.ended-page]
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

// r[verify api.model-expectation]
#[test]
fn http_passed_check_against_an_expected_violation_sends_the_expectation_text() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::manager_tests::tla_submission());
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
    let id = crate::manager_tests::tla_submission().id;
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
