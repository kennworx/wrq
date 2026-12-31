#[test]
fn generated_cancel_matches_exec_for_id_scope_and_refusal() {
    let (seed_tx, seed_rx) = mpsc::sync_channel(2);
    let setup = |coordinator: &mut Manager<SqliteStore>| {
        let mut other = crate::fixtures::container_submission("other").unwrap();
        other.source.worktree = "/other".into();
        crate::fixtures::submit(coordinator, other, 3000).unwrap();
        let latest = crate::fixtures::container_submission("latest").unwrap();
        crate::fixtures::submit(coordinator, latest, 2000).unwrap();
        seed_tx.send(coordinator.state.clone()).unwrap();
    };
    let exec_fixture = Fixture::with_state(setup);
    let http_fixture = Fixture::with_state(setup);
    let seeds = [seed_rx.recv().unwrap(), seed_rx.recv().unwrap()];
    for (id, worktree) in [
        (Some("job-1"), None),
        (Some("job-1"), Some("/a")),
        (None, Some("/a")),
        (Some("missing"), None),
    ] {
        for (fixture, seed) in [&exec_fixture, &http_fixture].into_iter().zip(&seeds) {
            let seed = seed.clone();
            fixture.configure(move |coordinator| coordinator.state = seed);
        }
        let mut request = Request::new("cancel");
        request.id = id.map(str::to_owned);
        request.worktree = worktree.map(str::to_owned);
        let generated = wrq_api::client::wrq::client_cancel::request(
            &format!("http://{}", http_fixture.address),
            &wrq_api::client::wrq::client_cancel::Request {
                body: serde_json::from_value(serde_json::to_value(&request).unwrap()).unwrap(),
            },
        )
        .unwrap();
        let body = std::str::from_utf8(generated.body()).unwrap();
        let (status, value) = http_fixture.json("POST", generated.uri().path(), body);
        match exec_fixture.call(request) {
            Ok(exec) => {
                assert_eq!(status, 200, "{value}");
                let _: wrq_api::types::ClientStatus =
                    serde_json::from_value(value.clone()).unwrap();
                if id.is_none() {
                    assert_eq!(exec.jobs[0].id, "latest");
                }
                assert_eq!(value["jobs"][0]["id"], exec.jobs[0].id);
                assert_eq!(
                    value["jobs"][0]["phase"],
                    serde_json::to_value(&exec.jobs[0].phase).unwrap()
                );
            }
            Err(error) => {
                let expected = crate::service::error_response(&error, wrq_core::PROTOCOL_VERSION);
                assert_eq!(value["error"], expected.error.unwrap());
                assert_eq!(value["code"], expected.code);
                assert_ne!(status, 200);
            }
        }
    }
}

// r[verify jobs.bulk-scope]
#[test]
fn manager_credential_controls_foreign_jobs() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let path = dir.path().join("manager");
    let secret = uuid::Uuid::new_v4().simple().to_string();
    std::fs::write(&path, &secret).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let fixture = Fixture::with_state(|coordinator| {
        let mut config = coordinator.state.ledger.config().clone();
        config.manager_credential_file = Some(path.clone());
        coordinator.state.ledger.reload(config);
        for (id, worktree, project) in [
            ("other", "/other", "target"),
            ("tree", "/other", "separate"),
            ("project", "/elsewhere", "target"),
            ("resolved-ci", "/ci", "repo-27"),
            ("unknown-ci", "/ci", "repo-28"),
            ("passed", "/past", "finished"),
        ] {
            let mut job = crate::fixtures::container_submission(id).unwrap();
            job.source.worktree = worktree.into();
            job.source.project = project.into();
            crate::fixtures::submit(coordinator, job, 1).unwrap();
            let job = coordinator.state.jobs.get_mut(id).unwrap();
            if worktree == "/ci" {
                let mut source = forgejo_source();
                source.project = if id == "resolved-ci" {
                    "owner/repo"
                } else {
                    project
                }
                .into();
                job.forgejo = Some(source);
            } else if id == "passed" {
                job.phase = wrq_runner::Phase::Ended;
                job.outcome = Some(wrq_runner::Outcome::Passed);
            }
        }
    });
    let mut body = serde_json::to_value(Request::new("cancel")).unwrap();
    body["id"] = "other".into();
    body["worktree"] = "/a".into();
    for credential in [None, Some(uuid::Uuid::new_v4().to_string())] {
        if let Some(credential) = credential {
            body["manager_credential"] = credential.into();
        }
        let (status, value) = fixture.json("POST", "/api/v1/client/cancel", &body.to_string());
        assert_eq!(status, 400);
        assert_eq!(
            value["error"],
            "job other belongs to worktree /other\nManager credential absent or invalid"
        );
    }
    let mut unscoped = Request::new("cancel");
    unscoped.id = Some("other".into());
    fixture.call(unscoped).unwrap_err();
    body["manager_credential"] = secret.clone().into();
    let (status, value) = fixture.json("POST", "/api/v1/client/cancel", &body.to_string());
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["jobs"][0]["manager_note"], "cancelled by the Manager");
    assert!(!value.to_string().contains(&secret));
    let (_, detail) = fixture.get("/api/v1/jobs/other");
    assert_eq!(detail["note"], "cancelled by the Manager");
    assert!(!detail.to_string().contains(&secret));

    let mut bulk = Request::new("cancel-all");
    fixture.call(bulk.clone()).unwrap_err();
    bulk.manager_credential = crate::model::ManagerCredential::read(&path);
    fixture.call(bulk.clone()).unwrap_err();
    bulk.worktree = Some("/other".into());
    let reply = fixture.call(bulk.clone()).unwrap();
    assert_eq!(
        reply
            .jobs
            .iter()
            .map(|job| job.id.as_str())
            .collect::<Vec<_>>(),
        ["tree"]
    );
    bulk.worktree = None;
    bulk.cancel_project = Some("target".into());
    let (status, value) = fixture.json(
        "POST",
        "/api/v1/client/cancel-all",
        &serde_json::to_string(&bulk).unwrap(),
    );
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(value["jobs"][0]["id"], "project");
    assert!(!format!("{bulk:?}").contains(&secret));
    let mut cancel = Request::new("cancel");
    cancel
        .manager_credential
        .clone_from(&bulk.manager_credential);
    cancel.worktree = Some("/past".into());
    let passed = fixture.call(cancel.clone()).unwrap().jobs.remove(0);
    assert_eq!(passed.outcome, Some(wrq_runner::Outcome::Passed));
    assert_eq!(passed.manager_note, None);
    cancel.id = Some("other".into());
    fixture.configure(|coordinator| {
        coordinator
            .state
            .jobs
            .get_mut("other")
            .unwrap()
            .manager_note = Some("earlier attribution".into())
    });
    let ended = fixture.call(cancel).unwrap().jobs.remove(0);
    assert_eq!(ended.manager_note.as_deref(), Some("earlier attribution"));
    for (project, expected) in [
        ("repo-27", None),
        ("owner/repo", Some("resolved-ci")),
        ("repo-28", Some("unknown-ci")),
    ] {
        bulk.cancel_project = Some(project.into());
        let reply = fixture.call(bulk.clone()).unwrap();
        assert_eq!(reply.jobs.first().map(|job| job.id.as_str()), expected);
    }
}

// r[verify jobs.credential-isolation]
#[test]
fn manager_credential_is_not_passed_to_an_ordinary_job() {
    use std::os::unix::fs::PermissionsExt as _;

    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let path = dir.path().join("private-manager-file");
    let secret = uuid::Uuid::new_v4().simple().to_string();
    std::fs::write(&path, &secret).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut config = coordinator.state.ledger.config().clone();
    config.manager_credential_file = Some(path.clone());
    coordinator.state.ledger.reload(config);
    let admission = coordinator.state.ledger.admit_all().remove(0);
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.cpu_ids.clone_from(&admission.cpus);
    job.phase = wrq_runner::Phase::Running;
    std::fs::write(
        job.tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine\n    command: [sh, -c, 'echo ordinary; sleep 300']\n",
    )
    .unwrap();
    let runner = wrq_runner::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    let attempt = crate::service::start_job(
        coordinator.forge,
        &runner,
        job,
        &admission,
        None,
        None,
        None,
    )
    .unwrap();
    let result = fake.docker(&["inspect", attempt.main_container_id.as_deref().unwrap()]);
    assert_eq!(result.code, 0);
    let inspect: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let mut cancel = Request::new("cancel");
    cancel.id = Some("job-1".into());
    cancel.manager_credential = crate::ManagerCredential::read(&path);
    let reply = coordinator.handle(&cancel, 2).unwrap();
    runner.cancel("job-1").unwrap();
    let logs = format!("{:?}", runner.logs("job-1").unwrap());
    assert!(logs.contains("ordinary"));
    for output in [
        inspect[0]["Mounts"].to_string(),
        inspect[0]["Config"]["Env"].to_string(),
        serde_json::to_string(&reply).unwrap(),
        logs,
    ] {
        assert!(!output.contains(&secret));
        assert!(!output.contains(path.to_str().unwrap()));
    }
}

// r[verify jobs.worktree-scope]
#[test]
fn other_worktree_job_controls_are_refused_by_http_and_exec() {
    let _fake = wrq_runner::MockEngine::install();
    for verb in ["cancel", "priority", "pause", "resume"] {
        let setup = |coordinator: &mut Manager<SqliteStore>| {
            let mut other = crate::fixtures::container_submission("other").unwrap();
            other.source.worktree = "/other".into();
            crate::fixtures::submit(coordinator, other, 1).unwrap();
        };
        let exec = Fixture::with_state(setup);
        let http = Fixture::with_state(setup);
        let mut request = Request::new(verb);
        request.id = Some("other".into());
        request.worktree = Some("/a".into());
        request.priority = Some(7);
        let value = serde_json::to_value(&request).unwrap();
        macro_rules! generated {
            ($route:ident, $type:ty) => {{
                let body: $type = serde_json::from_value(value.clone()).unwrap();
                wrq_api::client::wrq::$route::request(
                    &format!("http://{}", http.address),
                    &wrq_api::client::wrq::$route::Request { body },
                )
                .unwrap()
            }};
        }
        let generated = match verb {
            "cancel" => generated!(client_cancel, wrq_api::types::ClientCancelRequest),
            "priority" => generated!(client_priority, wrq_api::types::ClientPriorityRequest),
            "pause" => generated!(client_pause, wrq_api::types::ClientPauseRequest),
            _ => generated!(client_resume, wrq_api::types::ClientResumeRequest),
        };
        let (status, response) = http.json(
            "POST",
            generated.uri().path(),
            std::str::from_utf8(generated.body()).unwrap(),
        );
        let error = exec.call(request).unwrap_err();
        let expected = crate::service::error_response(&error, wrq_core::PROTOCOL_VERSION);
        assert_eq!(
            expected.error.as_deref(),
            Some("job other belongs to worktree /other"),
            "{verb}"
        );
        assert_eq!(expected.code, 64);
        assert_eq!(status, 400);
        assert_eq!(response["error"], expected.error.unwrap());
        assert_eq!(response["code"], expected.code);
    }
}

fn model_control_success_matches_exec(
    verb: &'static str,
    exec: &Fixture,
    http: &Fixture,
    seeds: &[crate::State; 2],
) {
    let id = crate::manager_tests::tla_submission().id;
    for (fixture, seed) in [exec, http].into_iter().zip(seeds) {
        let seed = seed.clone();
        let id = id.clone();
        fixture.configure(move |coordinator| {
            coordinator.state = seed;
            if matches!(verb, "freeze" | "unfreeze") {
                coordinator
                    .state
                    .ledger
                    .withdraw(&wrq_core::JobId::new("job-1"));
                coordinator.state.ledger.admit_all();
                coordinator.state.jobs.get_mut(&id).unwrap().phase = wrq_runner::Phase::Running;
            }
            if verb == "release" {
                let mut hold = Request::new("hold");
                hold.id = Some(id.clone());
                coordinator.handle(&hold, 2).unwrap();
            }
        });
    }
    let mut request = Request::new(verb);
    request.id = Some(id);
    if verb == "hold" {
        request.reason = Some("maintenance".into());
    }
    let body = serde_json::to_string(&request).unwrap();
    let (status, value) = http.json("POST", &format!("/api/v1/client/{verb}"), &body);
    let expected = exec.call(request).unwrap();
    assert_eq!(status, 200, "{value}");
    let _: wrq_api::types::ClientStatus = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(value["jobs"][0]["id"], expected.jobs[0].id);
    assert_eq!(value["jobs"][0]["frozen"], expected.jobs[0].frozen);
    assert_eq!(
        value["jobs"][0]["held"],
        serde_json::json!(expected.jobs[0].held)
    );
}

#[test]
fn generated_job_and_model_controls_match_exec() {
    let (exec, http, seeds) = job_control_fixtures();
    for verb in ["freeze", "unfreeze", "hold", "release"] {
        model_control_success_matches_exec(verb, &exec, &http, &seeds);
    }
    job_controls_match_exec(false, &exec, &http, &seeds);
    job_controls_match_exec(true, &exec, &http, &seeds);
}

fn model_control_refusal_matches_exec(verb: &str, exec: &Fixture, http: &Fixture) {
    let mut request = Request::new(verb);
    request.id = Some("missing".into());
    let body = serde_json::to_string(&request).unwrap();
    let (status, value) = http.json("POST", &format!("/api/v1/client/{verb}"), &body);
    let expected = crate::service::error_response(
        &exec.call(request).unwrap_err(),
        wrq_core::PROTOCOL_VERSION,
    );
    assert_ne!(status, 200);
    assert_eq!(value["error"], expected.error.unwrap());
    assert_eq!(value["code"], expected.code);
}

// r[verify jobs.container-controls]
#[test]
fn generated_model_control_refusals_match_exec() {
    let exec = Fixture::new();
    let http = Fixture::new();
    for verb in ["freeze", "unfreeze", "hold", "release"] {
        model_control_refusal_matches_exec(verb, &exec, &http);
    }
}

fn job_control_fixtures() -> (Fixture, Fixture, [crate::State; 2]) {
    let (seed_tx, seed_rx) = mpsc::sync_channel(2);
    let setup = |coordinator: &mut Manager<SqliteStore>| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[2,3,4,5,6,7,8,9]\ngeneral=[0,1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        crate::fixtures::submit(coordinator, crate::manager_tests::tla_submission(), 1).unwrap();
        seed_tx.send(coordinator.state.clone()).unwrap();
    };
    let exec_fixture = Fixture::with_state(setup);
    let http_fixture = Fixture::with_state(setup);
    let seeds = [seed_rx.recv().unwrap(), seed_rx.recv().unwrap()];
    (exec_fixture, http_fixture, seeds)
}

fn job_controls_match_exec(
    scoped: bool,
    exec_fixture: &Fixture,
    http_fixture: &Fixture,
    seeds: &[crate::State; 2],
) {
    // Restore each independent interface's original state before each parity case.
    for (verb, valid) in [
        ("priority", true),
        ("priority", false),
        ("pause", true),
        ("pause", false),
        ("resume", true),
        ("resume", false),
    ] {
        let id = crate::manager_tests::tla_submission().id;
        for (fixture, seed) in [exec_fixture, http_fixture].into_iter().zip(seeds) {
            let seed = seed.clone();
            let id = id.clone();
            fixture.configure(move |coordinator| {
                coordinator.state = seed;
                if verb == "pause" && valid {
                    coordinator
                        .state
                        .ledger
                        .withdraw(&wrq_core::JobId::new("job-1"));
                    coordinator.state.ledger.admit_all();
                    coordinator.state.jobs.get_mut(&id).unwrap().phase = wrq_runner::Phase::Running;
                }
                if verb == "resume" && valid {
                    coordinator
                        .state
                        .ledger
                        .withdraw(&wrq_core::JobId::new(&id));
                    std::fs::create_dir_all(
                        coordinator.root.join("attempts/checkpoints").join(&id),
                    )
                    .unwrap();
                    let job = coordinator.state.jobs.get_mut(&id).unwrap();
                    job.phase = wrq_runner::Phase::Paused;
                    job.outcome = Some(wrq_runner::Outcome::Paused("paused on request".into()));
                    job.checkpoint = Some(wrq_runner::Checkpoint {
                        attempt: id.clone(),
                        recovery: wrq_runner::Recovery {
                            cpus: 4,
                            fingerprint: None,
                        },
                    });
                }
            });
        }
        let mut request = Request::new(verb);
        request.id = Some(if valid { id.clone() } else { "missing".into() });
        if scoped {
            request.worktree = Some(crate::manager_tests::tla_submission().source.worktree);
        }
        if verb == "priority" {
            request.priority = Some(42);
        }
        if verb == "resume" {
            request.resume = Some(crate::Resume {
                size: Some(wrq_core::Size::Medium),
                timeout_secs: Some(7200),
                memory_mib: Some(2048),
            });
        }
        let body = serde_json::to_string(&request).unwrap();
        let (status, value) = http_fixture.json("POST", &format!("/api/v1/client/{verb}"), &body);
        match exec_fixture.call(request) {
            Ok(exec) => {
                assert!(valid, "{verb} unexpectedly succeeded");
                assert_eq!(status, 200, "{verb}: {value}");
                let _: wrq_api::types::ClientStatus =
                    serde_json::from_value(value.clone()).unwrap();
                assert_eq!(value["jobs"][0]["id"], exec.jobs[0].id);
                assert_eq!(
                    value["jobs"][0]["phase"],
                    serde_json::to_value(&exec.jobs[0].phase).unwrap()
                );
                assert_eq!(
                    value["jobs"][0]["priority"],
                    serde_json::to_value(exec.jobs[0].priority).unwrap()
                );
                assert_eq!(
                    value["jobs"][0]["pause_requested"],
                    exec.jobs[0].pause_requested
                );
                assert_eq!(
                    value["jobs"][0]["resume"],
                    serde_json::to_value(&exec.jobs[0].resume).unwrap()
                );
            }
            Err(error) => {
                assert!(!valid, "{verb}: {error}");
                let expected = crate::service::error_response(&error, wrq_core::PROTOCOL_VERSION);
                assert_ne!(status, 200, "{verb}");
                assert_eq!(value["error"], expected.error.unwrap(), "{verb}");
                assert_eq!(value["code"], expected.code, "{verb}");
            }
        }
    }
}

fn queue_control_fixture() -> Fixture {
    Fixture::with_state(|coordinator| {
        coordinator.config_path = Some(coordinator.root.join("reload-test.toml"));
    })
}

// r[verify jobs.queue-hold]
#[test]
fn generated_queue_controls_match_exec() {
    let _fake = wrq_runner::MockEngine::install();
    let exec_fixture = queue_control_fixture();
    let http_fixture = queue_control_fixture();
    for (verb, held, valid_config, reason) in [
        ("queue-hold", false, true, None),
        ("queue-hold", false, true, Some("maintenance")),
        ("queue-hold", true, true, Some("maintenance")),
        ("queue-release", true, true, None),
        ("queue-release", false, true, None),
        ("reload", false, true, None),
        ("reload", false, false, None),
    ] {
        for fixture in [&exec_fixture, &http_fixture] {
            fixture.call(Request::new("queue-release")).unwrap();
            if held {
                fixture.call(Request::new("queue-hold")).unwrap();
            }
            std::fs::write(
                fixture.root.path().join("reload-test.toml"),
                if valid_config {
                    "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'"
                } else {
                    "invalid = ["
                },
            )
            .unwrap();
        }
        let mut request = Request::new(verb);
        request.reason = reason.map(str::to_owned);
        let json = serde_json::to_value(&request).unwrap();
        let base = format!("http://{}", http_fixture.address);
        let generated = match verb {
            "queue-hold" => wrq_api::client::wrq::client_queue_hold::request(
                &base,
                &wrq_api::client::wrq::client_queue_hold::Request {
                    body: serde_json::from_value(json).unwrap(),
                },
            )
            .unwrap(),
            "queue-release" => wrq_api::client::wrq::client_queue_release::request(
                &base,
                &wrq_api::client::wrq::client_queue_release::Request {
                    body: serde_json::from_value(json).unwrap(),
                },
            )
            .unwrap(),
            _ => wrq_api::client::wrq::client_reload::request(
                &base,
                &wrq_api::client::wrq::client_reload::Request {
                    body: serde_json::from_value(json).unwrap(),
                },
            )
            .unwrap(),
        };
        let (status, value) = http_fixture.json(
            "POST",
            generated.uri().path(),
            std::str::from_utf8(generated.body()).unwrap(),
        );
        match exec_fixture.call(request) {
            Ok(exec) => {
                assert_eq!(status, 200, "{verb}: {value}");
                if verb == "reload" {
                    let _: wrq_api::types::ClientReload =
                        serde_json::from_value(value.clone()).unwrap();
                    assert_eq!(
                        value["switching_to"],
                        serde_json::to_value(exec.switching_to).unwrap()
                    );
                } else {
                    let _: wrq_api::types::ClientQueueStatus =
                        serde_json::from_value(value.clone()).unwrap();
                    assert_eq!(
                        value["queue_hold"]["reason"],
                        serde_json::to_value(exec.queue_hold.map(|hold| hold.reason)).unwrap()
                    );
                }
            }
            Err(error) => {
                assert!(
                    verb != "reload" || !valid_config,
                    "reload unexpectedly refused: {error}"
                );
                let expected = crate::service::error_response(&error, wrq_core::PROTOCOL_VERSION);
                assert_ne!(status, 200, "{verb}");
                let actual = value["error"]
                    .as_str()
                    .unwrap()
                    .replace(&http_fixture.root.path().display().to_string(), "<root>");
                let expected_message = expected
                    .error
                    .unwrap()
                    .replace(&exec_fixture.root.path().display().to_string(), "<root>");
                assert_eq!(actual, expected_message, "{verb}");
                assert_eq!(value["code"], expected.code, "{verb}");
            }
        }
    }
}
