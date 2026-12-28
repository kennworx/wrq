#[test]
fn client_ls_large_pages_cover_jobs_in_order() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut template = coordinator.state.jobs["job-1"].clone();
        template.attempt = Some(crate::AttemptStatus {
            timeout_ms: None,
            level_series: (1..=1)
                .map(|n| crate::level_facts_tests::record("level", n))
                .collect(),
            level_sequence: 1,
            facts: None,
            host: "local".into(),
            started_ms: 0,
            ended_ms: Some(100),
            memory_limit: 1 << 29,
            usage: wrq_runner::ResourceUse::default(),
            last_output_ms: None,
            steps: vec![wrq_runner::Step {
                timestamp_ms: 10,
                depth: 1,
                name: "compile project".into(),
                status: "passed".into(),
            }],
            diagnostics: vec![],
            cpu_history: crate::model::CpuHistory::default(),
            series: vec![crate::ResourceSample {
                timestamp_ms: 100,
                cpu_millis: 500,
                memory: 1024,
                containers: [(
                    "job".into(),
                    wrq_runner::ContainerMemory {
                        anon_mib: 1,
                        file_mib: 2,
                        active_file_mib: 1,
                        current_mib: 3,
                        container_name: None,
                    },
                )]
                .into_iter()
                .collect(),
            }],
            frozen: false,
            overload_freeze: None,
            runner_instance: None,
            pause_requested: false,
            oom_reason: None,
            scratch_dir: None,
            log_lines: None,
        });
        template.tree = "/home/sergey/projects/example/worktree".into();
        template.job_file = "path/to/project/.wrq.toml".into();
        for n in 0..5_000 {
            let mut job = template.clone();
            job.id = format!("ended-{n:05}");
            job.phase = wrq_runner::Phase::Ended;
            job.ended_ms = Some(n);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
        for n in 0..49 {
            let mut job = template.clone();
            job.id = format!("active-{n:02}");
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let mut expected: Vec<_> = (0..49).map(|n| format!("active-{n:02}")).collect();
    expected.push("job-1".into());
    expected.extend((0..5_000).rev().map(|n| format!("ended-{n:05}")));
    let mut ids = Vec::new();
    let mut path = "/api/v1/client/ls".to_owned();
    let start = std::time::Instant::now();
    loop {
        let (status, headers, bytes) = fixture.raw("GET", &path);
        if ids.is_empty() {
            let timing = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("server-timing"))
                .unwrap();
            eprintln!(
                "first page: {} bytes, HTTP {:?}, {}: {}",
                bytes.len(),
                start.elapsed(),
                timing.0,
                timing.1
            );
            assert!(start.elapsed() < Duration::from_secs(2));
            let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(page["jobs"].as_array().unwrap().len(), 50);
        }
        assert_eq!(status, 200);
        assert!(bytes.len() < 1024 * 1024);
        let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let jobs = page["jobs"].as_array().unwrap();
        assert_ne!(jobs.len(), 0);
        let listed = &jobs[0];
        assert!(
            listed["attempt"].get("level_series").is_none(),
            "listing must omit level series"
        );
        assert!(serde_json::to_vec(listed).unwrap().len() < 1000);
        assert!(listed.get("id").is_some());
        assert!(listed.get("source").is_some());
        assert!(listed.get("phase").is_some());
        if ids.is_empty() {
            eprintln!(
                "listed job bytes: {}",
                serde_json::to_vec(&jobs[1]).unwrap().len()
            );
        }
        ids.extend(
            jobs.iter()
                .map(|job| job["id"].as_str().unwrap().to_owned()),
        );
        match page["next"].as_str() {
            Some(cursor) => path = format!("/api/v1/client/ls?limit=200&before={cursor}"),
            None => break,
        }
    }
    assert_eq!(ids, expected);
    let (status, detail) = fixture.get("/api/v1/client/status?id=active-00");
    assert_eq!(status, 200);
    assert!(detail["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|job| job["id"] == "active-00"
            && job["attempt"]["level_series"]
                .as_array()
                .is_some_and(|series| !series.is_empty())));
}

#[test]
fn client_ls_returns_a_single_job_over_the_page_bound() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "x".repeat(930_000);
        let mut second = job.clone();
        second.id = "second".into();
        second.name = "small".into();
        coordinator.state.jobs.insert(second.id.clone(), second);
    });
    let (status, first) = fixture.get("/api/v1/client/ls");
    assert_eq!(status, 200);
    assert_eq!(first["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(first["next"], "job-1");
    let (status, second) = fixture.get("/api/v1/client/ls?before=job-1");
    assert_eq!(status, 200);
    assert_eq!(second["jobs"][0]["id"], "second");
    assert!(second.get("next").is_none());
}

#[test]
fn client_ls_default_pages_active_first() {
    let fixture = Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        for n in 0..149 {
            let mut job = template.clone();
            job.id = format!("active-{n:03}");
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
        for n in 0..500 {
            let mut job = template.clone();
            job.id = format!("ended-{n:03}");
            job.phase = wrq_runner::Phase::Ended;
            job.submitted_ms = n;
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let (status, first) = fixture.get("/api/v1/client/ls");
    assert_eq!(status, 200);
    assert_eq!(first["jobs"].as_array().unwrap().len(), 50);
    assert_eq!(first["jobs"][49]["id"], "active-049");
    assert_eq!(first["next"], "active-049");
    let (status, second) = fixture.get("/api/v1/client/ls?before=active-049");
    assert_eq!(status, 200);
    assert_eq!(second["jobs"][0]["id"], "active-050");
    let (status, few_active) = fixture.get("/api/v1/client/ls?id=ended-001");
    assert_eq!(status, 200);
    assert_eq!(few_active["jobs"].as_array().unwrap().len(), 1);
}

#[test]
fn client_ls_preserves_scoped_reference_and_host_state() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.host = Some("fixture".into());
        job.source.owner = Some("alice".into());
        let mut source = job.source.clone();
        source.worktree = "/reference".into();
        source.owner = Some("bob".into());
        job.references.push(crate::JobReference {
            source,
            name: "reference-name".into(),
            submitted_ms: Some(123),
        });
    });
    let (status, body) = fixture.get("/api/v1/client/ls?worktree=%2Freference");
    assert_eq!(status, 200);
    assert_eq!(body["jobs"][0]["name"], "reference-name");
    assert_eq!(body["jobs"][0]["source"]["worktree"], "/reference");
    assert_eq!(body["jobs"][0]["source"]["owner"], "alice");
    assert_eq!(body["jobs"][0]["host_state"], "up");
}

#[test]
fn client_ls_caps_active_jobs_too() {
    let fixture = Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        for n in 0..250 {
            let mut job = template.clone();
            job.id = format!("active-{n:03}");
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let (status, body) = fixture.get("/api/v1/client/ls?limit=200");
    assert_eq!(status, 200);
    assert_eq!(body["jobs"].as_array().unwrap().len(), 200);
}

#[test]
fn generated_other_reads_match_exec() {
    use crate::Store;
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.local_host = Some("fixture".into());
        let entry = crate::store_tests::run("a", "Spec.cfg", 100);
        coordinator
            .store
            .record_run(&entry, &[crate::store_tests::level(1)])
            .unwrap();
    });
    let mut runs = Request::new("runs");
    let mut query = crate::history_query_tests::query();
    query.complete = Some(true);
    query.comparable = Some(true);
    runs.runs = Some(query);
    let mut series = Request::new("series");
    series.id = Some("a".into());
    for (path, request) in [
        ("/api/v1/client/capabilities", Request::new("capabilities")),
        ("/api/v1/client/queue-status", Request::new("queue-status")),
        ("/api/v1/client/runs?project=p&job=model&configuration=Spec.cfg&complete=true&comparable=true", runs),
        ("/api/v1/client/series?id=a", series),
    ] {
        let exec = serde_json::to_value(fixture.call(request).unwrap()).unwrap();
        let (status, value) = fixture.get(path);
        assert_eq!(status, 200, "{path}");
        assert_eq!(value, exec, "{path}");
    }
    assert_eq!(
        fixture
            .raw(
                "GET",
                "/api/v1/client/runs?project=p&job=model&configuration=x&complete=bad"
            )
            .0,
        400
    );
}

#[test]
fn generated_series_refusal_matches_exec_error() {
    let fixture = Fixture::new();
    let mut request = Request::new("series");
    request.id = Some("missing".into());
    let error = fixture.call(request).unwrap_err();
    let (status, value) = fixture.get("/api/v1/client/series?id=missing");
    assert_eq!(status, 404);
    assert_eq!(value["error"], error.to_string());
    assert_eq!(value["code"], 64);
}

#[test]
fn generated_runs_rejects_missing_parameters_and_invalid_flags() {
    let fixture = Fixture::new();
    for query in [
        "job=model&configuration=x",
        "project=p&configuration=x",
        "project=p&job=model",
        "project=p&job=model&configuration=x&comparable=bad",
    ] {
        assert_eq!(
            fixture
                .raw("GET", &format!("/api/v1/client/runs?{query}"))
                .0,
            400
        );
    }
}

#[test]
fn jobs_list_contract_matches_mixed_http_answers() {
    let fixture = Fixture::with_state(|coordinator| {
        let container = coordinator.state.jobs.get_mut("job-1").unwrap();
        container.phase = wrq_runner::Phase::Ended;
        container.outcome = Some(wrq_runner::Outcome::Failed(7));
        container.source.branch = Some("feature".into());
        container.forgejo = Some(forgejo_source());
        let mut tla = container.clone();
        tla.forgejo = None;
        tla.id = "tla-1".into();
        tla.name = "model".into();
        tla.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
        tla.tla = Some(wrq_core::TlaInput {
            configuration: "Spec.cfg".into(),
            size: None,
            identity: "test".into(),
        });
        tla.phase = wrq_runner::Phase::Running;
        tla.outcome = None;
        tla.source.branch = None;
        tla.source.project = "models".into();
        tla.source.worktree = "/models".into();
        let mut quint = tla.clone();
        quint.id = "quint-1".into();
        quint.name = "q".into();
        quint.job_file = "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']".into();
        quint.phase = wrq_runner::Phase::Paused;
        quint.outcome = Some(wrq_runner::Outcome::Paused("paused for test".into()));
        let mut capped = quint.clone();
        capped.id = "cap-1".into();
        capped.outcome = Some(wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
            wrq_runner::PauseKind::Cap,
            "at cap",
        )));
        let mut attempt =
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after("cap-1", 0, &[]));
        attempt.level_series = crate::progress_tests::shrinking_series();
        attempt.usage.container_count = Some(3);
        capped.attempt = Some(attempt);
        let mut early = capped.clone();
        early.id = "early-1".into();
        early.attempt.as_mut().unwrap().level_series.truncate(1);
        early.attempt.as_mut().unwrap().usage.container_count = None;
        coordinator.state.jobs.insert(tla.id.clone(), tla);
        coordinator.state.jobs.insert(quint.id.clone(), quint);
        coordinator.state.jobs.insert(capped.id.clone(), capped);
        coordinator.state.jobs.insert(early.id.clone(), early);
    });
    for (suffix, expected) in [
        ("", 5),
        ("?kind=tla", 1),
        ("?outcome=failed", 1),
        ("?project=models", 4),
        ("?worktree=%2Fmodels", 4),
        ("?project=not-found", 0),
        ("?worktree=not-found", 0),
    ] {
        let (status, value) = fixture.get(&format!("/api/v1/jobs{suffix}"));
        assert_eq!(status, 200);
        assert_eq!(value.as_array().unwrap().len(), expected, "{suffix}");
        if suffix.is_empty() {
            let jobs = value.as_array().unwrap();
            assert_eq!(jobs.len(), 5);
            let ci = jobs.iter().find(|job| job["id"] == "job-1").unwrap();
            assert_eq!(ci["forgejo"]["project"], "sergey/ruex");
            assert_eq!(ci["forgejo"]["run"], 2739);
            let cap = jobs.iter().find(|job| job["id"] == "cap-1").unwrap();
            assert!(cap["forgejo"].is_null());
            assert_eq!(cap["container_count"], 3);
            assert_eq!(cap["pause"]["kind"], "cap");
            assert_eq!(cap["pause"]["tla"]["progress"]["estimate"]["state"], "eta");
            let early = jobs.iter().find(|job| job["id"] == "early-1").unwrap();
            assert!(early["container_count"].is_null());
            assert_eq!(
                early["pause"]["tla"]["progress"]["estimate"]["state"],
                "withheld"
            );
        }
        let typed: Vec<wrq_api::types::PageJobsRow> =
            serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), value, "{suffix}");
    }
}

pub(crate) fn forgejo_source() -> crate::ForgejoSource {
    crate::ForgejoSource {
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
        actor: None,
        event: None,
        resolved_repository: true,
    }
}

fn contract_fixture() -> Fixture {
    Fixture::with_state(|coordinator| {
        let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/arm64"]);
        pool.hosts.get_mut("0").unwrap().ledger.reload(
            wrq_core::HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[1]\ntopology=[{id=0,kind='performance',core_id=0,siblings=[0]},{id=1,kind='efficiency',core_id=1,siblings=[1]}]\npolicy='prefer-performance'\nmix=false\n[cpus.jobs]\ngate='require-efficiency'\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n[container]\nmemory_cap='512MiB'\n[tools]\nmax_size='10GiB'\n[forges.forgejo]\nkind = 'forgejo'\napi_url='http://forgejo/api/v1'\nrepositories=['owner/repo']\ntoken_file='/token'\nfreeze_cap_secs=30").unwrap(),
        );
        for (host, id) in [("0", "occupying-0"), ("1", "occupying-1")] {
            let ledger = &mut pool.hosts.get_mut(host).unwrap().ledger;
            ledger
                .submit_with_tmpfs(
                    wrq_core::JobRequest {
                        id: wrq_core::JobId::new(id),
                        kind: wrq_core::JobKind::Container,
                        priority: None,
                        cpus: Some(1),
                        memory_mib: Some(100),
                        size: None,
                    },
                    "fixture",
                    50,
                )
                .unwrap();
            ledger.admit_next().unwrap();
        }
        let host = &mut pool.hosts.get_mut("0").unwrap().ledger;
        host.observe_disk(vec![wrq_core::DiskSpace {
            filesystem: "fixture".into(),
            free_bytes: 100_000_000_000,
            total_bytes: 200_000_000_000,
        }]);
        pool.hosts
            .get_mut("1")
            .unwrap()
            .ledger
            .freeze(&wrq_core::JobId::new("occupying-1"));
        pool.submit(wrq_core::PoolJob {
            source: None,
            name: None,
            request: wrq_core::JobRequest {
                id: wrq_core::JobId::new("waiting"),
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
        })
        .unwrap();
        coordinator.state.pool = Some(pool);
        let mut running = coordinator.state.jobs["job-1"].clone();
        running.id = "occupying-0".into();
        running.phase = wrq_runner::Phase::Running;
        running.attempt = Some(crate::AttemptStatus::from(
            &crate::level_facts_tests::attempt_after("occupying-0", 0, &[]),
        ));
        coordinator.state.jobs.insert(running.id.clone(), running);
    })
}

// The marker is emitted on the wire for older readers, not represented by the
// current generated types. Require it in every pool before comparing the rest.
fn strip_legacy_pool_mode(pool: &mut serde_json::Value) {
    if let Some(pool) = pool.as_object_mut() {
        assert_eq!(pool.remove("mode"), Some(serde_json::json!("limit")));
    }
}

pub(crate) fn assert_host_contract(mut answer: serde_json::Value) {
    let typed: Vec<wrq_api::types::Host> = serde_json::from_value(answer.clone()).unwrap();
    for host in answer.as_array_mut().unwrap() {
        strip_legacy_pool_mode(&mut host["tests_pool"]);
        if let Some(pool) = host.get_mut("lent_pool") {
            strip_legacy_pool_mode(pool);
        }
        for phase in ["running", "frozen"] {
            for admission in host[phase].as_array_mut().unwrap() {
                strip_legacy_pool_mode(&mut admission["tests_pool"]);
            }
        }
    }
    assert_eq!(serde_json::to_value(typed).unwrap(), answer);
}

fn assert_host_config_contract(mut config: serde_json::Value) {
    let typed: wrq_api::types::HostConfig = serde_json::from_value(config.clone()).unwrap();
    strip_legacy_pool_mode(&mut config["tests_pool"]);
    assert_eq!(serde_json::to_value(typed).unwrap(), config);
}

fn assert_config_response_contract(mut answer: serde_json::Value) {
    let typed: wrq_api::types::ConfigResponse = serde_json::from_value(answer.clone()).unwrap();
    if let Some(hosts) = answer.get_mut("hosts") {
        for host in hosts.as_array_mut().unwrap() {
            strip_legacy_pool_mode(&mut host["config"]["tests_pool"]);
        }
    } else {
        strip_legacy_pool_mode(&mut answer["config"]["tests_pool"]);
    }
    assert_eq!(serde_json::to_value(typed).unwrap(), answer);
}
