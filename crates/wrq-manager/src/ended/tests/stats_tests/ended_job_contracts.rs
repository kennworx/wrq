/// Four ended container jobs, each one minute running after two minutes in the queue,: `gate` passed twice and failed once (`wrq`), `lint` passed (`other`).
/// the last one ended two hours ago. Memory declared 128 MiB each; peaks 64, 64, 128 and 32 MiB.
fn ended_jobs() -> Fixture {
    ended_jobs_with(|_| {})
}

fn ended_jobs_with(configure: impl FnOnce(&mut crate::State)) -> Fixture {
    Fixture::with_state(|coordinator| {
        let now = crate::service::now();
        let template = coordinator.state.jobs["job-1"].clone();
        let rows = [
            ("job-1", "wrq", wrq_runner::Outcome::Passed, 4, 64),
            ("job-2", "wrq", wrq_runner::Outcome::Passed, 6, 64),
            ("job-3", "wrq", wrq_runner::Outcome::Failed(1), 8, 128),
            ("job-4", "other", wrq_runner::Outcome::Passed, 120, 32),
        ];
        for (id, project, outcome, minutes_ago, peak_mib) in rows {
            let mut job = ended_job(
                &template,
                id,
                project,
                outcome,
                now - minutes_ago * 60_000,
                peak_mib,
            );
            job.forgejo = (id == "job-1").then(crate::http_tests::forgejo_source);
            // The oldest job ran before the meter was kept.
            if id == "job-4" {
                job.meter = crate::meter::Meter::default();
            }
            coordinator.state.jobs.insert(id.into(), job);
        }
        configure(&mut coordinator.state);
    })
}

fn ended_job(
    template: &crate::Job,
    id: &str,
    project: &str,
    outcome: wrq_runner::Outcome,
    ended: u64,
    peak_mib: u64,
) -> crate::Job {
    let mut job = template.clone();
    job.id = id.into();
    job.source.project = project.into();
    job.phase = wrq_runner::Phase::Ended;
    job.outcome = Some(outcome);
    job.submitted_ms = ended - 180_000;
    job.ended_ms = Some(ended);
    job.meter.used_at_ms = ended;
    job.meter.cpu_ms = 60_000;
    job.meter.mem_mib_ms = peak_mib * 60_000;
    job.attempt = Some(
        serde_json::from_value(json!({
            "host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(ended - 60_000).to_utc_text().unwrap(), "ended_at":wrq_core::UnixMillis::from_millis(ended).to_utc_text().unwrap(), "memory_limit":134_217_728,
            "usage":{"cpu_millis":0,"peak_cpu_millis":1500,"memory":0,"peak_memory":peak_mib << 20},
            "last_output_at":null,"steps":[],"diagnostics":[]
        }))
        .unwrap(),
    );
    job
}

fn names(body: &Value) -> Vec<(String, Value)> {
    body["names"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["name"].as_str().unwrap().to_owned(), row.clone()))
        .collect()
}

#[test]
fn history_contract_matches_ended_jobs_http_answers() {
    let fixture = ended_jobs();
    for (query, total, count) in [
        ("", 4, 4),
        ("?project=wrq&limit=1&offset=1", 3, 1),
        ("?kind=container&outcome=failed", 1, 1),
        ("?worktree=%2Fa&from=0", 4, 4),
        ("?worktree=%2Fa&from=0&to=1", 0, 0),
    ] {
        let (status, value) = fixture.get(&format!("/api/v1/history{query}"));
        assert_eq!(status, 200);
        assert_eq!(value["total"], total);
        assert_eq!(value["jobs"].as_array().unwrap().len(), count);
        if query.is_empty() {
            let jobs = value["jobs"].as_array().unwrap();
            let ci = jobs.iter().find(|job| job["id"] == "job-1").unwrap();
            assert_eq!(ci["forgejo"]["project"], "team/demo");
            assert_eq!(ci["forgejo"]["run"], 2739);
            let other = jobs.iter().find(|job| job["id"] == "job-2").unwrap();
            assert!(other["forgejo"].is_null());
        }
        if query == "?project=wrq&limit=1&offset=1" {
            assert_eq!(value["jobs"][0]["id"], "job-2");
            assert_eq!(value["jobs"][0]["peak_mem_gib"], 0.0625);
        }
        let typed: wrq_api::types::History = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), value, "{query}");
    }
}

#[test]
fn stats_contract_matches_ended_jobs_http_answers() {
    // Stats before !1579 (9d4bbc9a^). !1586 changed none of these fields;
    // the shared row types only gained optional forge metadata since then.
    #[derive(serde::Deserialize, serde::Serialize)]
    struct OldStats {
        window: String,
        runs: u64,
        names: Vec<wrq_api::types::StatsName>,
        overview: Vec<wrq_api::types::StatsOverview>,
        sizes: Vec<wrq_api::types::StatsSize>,
        totals: wrq_api::types::StatsTotals,
        choices: wrq_api::types::StatsChoices,
        #[serde(deserialize_with = "serde::Deserialize::deserialize")]
        metrics: Option<wrq_api::types::StatsMetrics>,
    }

    let fixture = ended_jobs();
    for (query, count) in [
        ("", 4),
        ("?project=wrq", 2),
        ("?outcome=failed", 1),
        ("?kind=tla", 0),
        ("?window=1h", 3),
    ] {
        let (status, value) = fixture.get(&format!("/api/v1/stats{query}"));
        assert_eq!(status, 200);
        assert_eq!(value["runs"], count, "{query}");
        // Filters affect matching jobs, not the three metered jobs in the host totals.
        assert_eq!(value["totals"]["runs"], 3, "{query}");
        if query.is_empty() {
            // Ledger meters do not supply CPU-hours to the HTTP response.
            assert_eq!(value["totals"]["used_cpu_h"], 0.0);
        }
        if query == "?window=1h" {
            assert!(value["totals"]["hours"].as_f64().unwrap() <= 1.0);
        }
        let typed: wrq_api::types::Stats = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), value, "{query}");
        let old: OldStats = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(old).unwrap(), value, "{query}");
    }
}

#[test]
fn saved_finished_job_with_oversized_sidecar_caps_keeps_stats_and_detail_readable() {
    let fixture = ended_jobs_with(|state| {
        // This two-hour-old job was accepted before sidecar caps were checked against the quota.
        let job = state.jobs.get_mut("job-4").unwrap();
        job.job_file
            .push_str("\n[jobs.gate.sidecars.db]\ncpus=2\nmemory='256MiB'\n");
    });
    for (window, count) in [("all", 4), ("1h", 3)] {
        let (status, body) = fixture.get(&format!("/api/v1/stats?window={window}"));
        assert_eq!(status, 200, "{window}: {body}");
        assert_eq!(body["runs"], count, "{window}");
    }
    let (status, body) = fixture.get("/api/v1/jobs/job-4");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["id"], "job-4");
}

// r[verify api.stats-groups]
#[test]
fn stats_overview_groups_by_project_and_keeps_model_kinds_separate() {
    let fixture = ended_jobs_with(|state| {
        state.jobs.get_mut("job-1").unwrap().forgejo = None;
        let model_sources = [
            ("tla", "spec='Spec'"),
            ("quint", "model='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']"),
        ];
        for (kind, declaration) in model_sources {
            for (name, from, project) in [
                ("a", "job-2", "models"),
                ("b", "job-1", "models"),
                ("c", "job-1", "wrq"),
            ] {
                let mut job = state.jobs[from].clone();
                job.id = format!("{kind}-{name}");
                job.name = name.into();
                job.source.project = project.into();
                let cfgs = if kind == "tla" {
                    format!("\ncfgs=['{name}.cfg']")
                } else {
                    String::new()
                };
                job.job_file = format!("[jobs.{name}]\nkind='{kind}'\n{declaration}{cfgs}");
                job.forgejo = None;
                state.jobs.insert(job.id.clone(), job);
            }
        }
    });
    let get = |query: &str| {
        let (status, body) = fixture.get(&format!("/api/v1/stats{query}"));
        assert_eq!(status, 200, "{body}");
        body
    };
    let body = get("");
    let overview = body["overview"].as_array().expect("overview rows");
    assert_eq!(overview.len(), 6);
    assert_eq!(body["names"].as_array().unwrap().len(), 7);
    for (project, runs, latest) in [("wrq", 3, "job-1"), ("other", 1, "job-4")] {
        let row = overview
            .iter()
            .find(|row| row["project"] == project && row["kind"] == "container")
            .unwrap();
        let filtered = get(&format!("?project={project}&kind=container"));
        let mut expected = filtered["names"][0].clone();
        expected["project"] = json!(project);
        assert_eq!(row, &expected);
        assert_eq!(row["runs"], runs);
        assert_eq!(row["latest_job"], latest);
    }
    for kind in ["tla", "quint"] {
        let row = overview
            .iter()
            .find(|row| row["kind"] == kind && row["project"] == "models")
            .unwrap();
        assert!(overview
            .iter()
            .any(|row| row["kind"] == kind && row["project"] == "wrq" && row["runs"] == 1));
        assert_eq!(row["runs"], 2);
        assert_eq!(row["outcomes"], json!({"passed": 2}));
        assert_eq!(row["latest_job"], format!("{kind}-b"));
        assert_eq!(row["running_s"]["median"], 60.0);
        assert_eq!(row["wait_s"]["median"], 120.0);
        assert!(row["waste_gib_h"].as_f64().unwrap() > 0.0);
        for field in [
            "name",
            "declared_gib",
            "peak_max_gib",
            "peak_median_gib",
            "peak_p95_gib",
            "ratio",
        ] {
            assert_eq!(row.get(field), Some(&Value::Null), "{kind}.{field}");
        }
        let filtered = get(&format!("?project=models&kind={kind}"));
        assert_eq!(filtered["overview"].as_array().unwrap().len(), 1);
        assert_eq!(filtered["overview"], json!([row]));
        assert_eq!(filtered["names"].as_array().unwrap().len(), 2);
    }
    assert_eq!(
        get("?project=other")["overview"],
        json!([overview
            .iter()
            .find(|row| row["project"] == "other")
            .unwrap()])
    );
    let recent = get("?window=1h&outcome=failed");
    assert_eq!(recent["overview"].as_array().unwrap().len(), 1);
    assert_eq!(recent["overview"][0]["latest_job"], "job-3");
    assert_eq!(get("?window=1h")["overview"].as_array().unwrap().len(), 5);
    let typed: wrq_api::types::Stats = serde_json::from_value(body.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), body);
}

// r[verify api.stats-filter]
#[test]
fn stats_ci_project_names_apply_to_history_and_filters() {
    let fixture = ended_jobs_with(|state| {
        for (id, repo, project) in [
            ("job-1", 2, "repo-2"),
            ("job-3", 7, "repo-7"),
            ("job-4", 2, "team/demo"),
        ] {
            let job = state.jobs.get_mut(id).unwrap();
            job.source.project = format!("repo-{repo}");
            let mut ci = crate::http_tests::forgejo_source();
            ci.repo_id = repo;
            ci.project = project.into();
            ci.resolved_repository = id == "job-4";
            job.forgejo = Some(ci);
        }
        state.jobs.get_mut("job-2").unwrap().source.project = "demo".into();
    });
    let (_, all) = fixture.get("/api/v1/stats");
    assert!(all.get("ci_by_forge").is_none());
    assert_eq!(
        all["choices"]["projects"],
        json!(["demo", "demo ci", "repo-7 ci"])
    );
    for (query, project, runs) in [
        ("project=demo+ci", "demo ci", 2),
        ("project=demo", "demo", 1),
        ("project=repo-7+ci", "repo-7 ci", 1),
        ("project=demo+ci&window=1h", "demo ci", 1),
    ] {
        let (status, stats) = fixture.get(&format!("/api/v1/stats?{query}"));
        assert_eq!(status, 200);
        assert_eq!(stats["overview"].as_array().unwrap().len(), 1, "{query}");
        assert_eq!(stats["overview"][0]["project"], project, "{query}");
        assert_eq!(stats["overview"][0]["runs"], runs, "{query}");
    }
}

#[test]
fn stats_keep_named_forge_repositories_with_the_same_id_separate() {
    let fixture = ended_jobs_with(|state| {
        let mut config = state.ledger.config().clone();
        let forge = crate::forgejo_ci_tests::host("https://alpha.invalid", "/unused", "/unused")
            .forges
            .remove("forgejo")
            .unwrap();
        config.forges.insert("alpha".into(), forge.clone());
        config.forges.insert("beta".into(), forge);
        state.ledger.reload(config);
        for (id, name, project) in [
            ("job-1", "alpha", "owner/alpha-only"),
            ("job-2", "beta", "repo-2"),
            ("job-3", "beta", "other/shared"),
        ] {
            let job = state.jobs.get_mut(id).unwrap();
            let mut source = crate::http_tests::forgejo_source();
            source.forge_name = Some(name.into());
            source.project = project.into();
            job.forgejo = Some(source);
        }
    });
    let (status, stats) = fixture.get("/api/v1/stats");
    assert_eq!(status, 200, "{stats}");
    assert_eq!(
        stats["ci_by_forge"],
        json!([
            {"forge_name":"alpha", "runs":1, "outcomes":{"passed":1}},
            {"forge_name":"beta", "runs":2, "outcomes":{"passed":1,"failed":1}}
        ])
    );
    let (_, filtered) = fixture.get("/api/v1/stats?project=beta%3A+shared+ci");
    assert_eq!(filtered["runs"], 2);
    assert_eq!(filtered["overview"][0]["project"], "beta: shared ci");
    assert_eq!(filtered["overview"][0]["runs"], 2);
}

// r[verify api.stats-groups]
#[test]
fn the_stats_answer_groups_ended_jobs_by_name_and_by_size() {
    let fixture = ended_jobs();
    let (status, body) = fixture.get("/api/v1/stats");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["window"], "all");
    assert_eq!(body["runs"], 4);
    let rows = names(&body);
    assert_eq!(rows.len(), 1, "one job name: {body}");
    let (name, row) = &rows[0];
    assert_eq!(
        name,
        &fixture.get("/api/v1/jobs/job-1").1["name"]
            .as_str()
            .unwrap()
    );
    assert_eq!(row["kind"], "container");
    assert_eq!(row["runs"], 4);
    assert_eq!(row["outcomes"], json!({"passed":3, "failed":1}));
    assert_eq!(row["declared_gib"], 0.125);
    assert_eq!(row["peak_max_gib"], 0.125);
    assert_eq!(row["ratio"], 1.0);
    assert_eq!(row["running_s"]["median"], 60.0);
    assert_eq!(row["wait_s"]["median"], 120.0);
    assert_eq!(row["peak_cpus_max"], 1.5);
    // The page opens the name's latest job: the one that ended most recently (job-1, four minutes ago).
    assert_eq!(row["latest_job"], "job-1");
    let sizes = body["sizes"].as_array().unwrap();
    assert_eq!(sizes.len(), 1);
    assert_eq!(sizes[0]["size"], "container");
    assert_eq!(sizes[0]["runs"], 4);
}

// r[verify api.stats-filter]
#[test]
fn the_stats_answer_filters_by_project_kind_outcome_and_window() {
    let fixture = ended_jobs();
    let runs = |query: &str| {
        let (status, body) = fixture.get(&format!("/api/v1/stats?{query}"));
        assert_eq!(status, 200, "{body}");
        body["runs"].clone()
    };
    assert_eq!(runs("project=wrq"), 2);
    assert_eq!(runs("project=other"), 1);
    assert_eq!(runs("outcome=failed"), 1);
    assert_eq!(runs("kind=container"), 4);
    assert_eq!(runs("kind=tla"), 0);
    assert_eq!(runs("project=wrq&outcome=passed"), 1);
    // Ended 4, 6, 8 and 120 minutes ago.
    assert_eq!(runs("window=1h"), 3);
    assert_eq!(runs("window=24h"), 4);
    assert_eq!(fixture.get("/api/v1/stats?window=2d").0, 400);
}

#[test]
fn the_stats_answer_leaves_out_jobs_that_have_not_ended_or_never_ran() {
    let fixture = Fixture::with_state(|_| {});
    let (status, body) = fixture.get("/api/v1/stats");
    assert_eq!(status, 200);
    assert_eq!(body["runs"], 0);
    assert_eq!(body["names"], json!([]));
    assert_eq!(body["overview"], json!([]));
    assert_eq!(body["sizes"], json!([]));
}

/// The stats answer for `query` when the only job is a model check paused as `pause`, resumed once.
// r[verify api.stats-choices]
#[test]
fn stats_choices_include_older_jobs_and_are_bounded() {
    let fixture = crate::http_tests::Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        for n in 0..5_000 {
            let mut job = template.clone();
            job.id = format!("ended-{n:05}");
            job.phase = wrq_runner::Phase::Ended;
            job.source.project = format!("project-{:04}", n % 600);
            job.ended_ms = Some(n);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let (status, _, bytes) = fixture.raw("GET", "/api/v1/stats");
    assert_eq!(status, 200);
    assert!(bytes.len() < 30_000);
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    let projects = value["choices"]["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 500);
    assert_eq!(projects[0], "project-0000");
    assert_eq!(value["choices"]["kinds"][0], "container");
    assert_eq!(value["choices"]["truncated"], true);
}

// r[verify api.stats-choices]
#[test]
fn stats_choices_omit_oversized_projects_and_flag_the_omission() {
    let fixture = crate::http_tests::Fixture::with_state(|coordinator| {
        coordinator
            .state
            .jobs
            .get_mut("job-1")
            .unwrap()
            .source
            .project = "x".repeat(129);
    });
    let (status, value) = fixture.get("/api/v1/stats");
    assert_eq!(status, 200);
    assert_eq!(value["choices"]["projects"], serde_json::json!([]));
    assert_eq!(value["choices"]["truncated"], true);
    assert_eq!(fixture.get("/api/v1/stats").1["choices"], value["choices"]);
}
