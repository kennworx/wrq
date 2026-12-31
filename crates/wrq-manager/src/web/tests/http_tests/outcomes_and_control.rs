#[test]
fn keyed_ended_detail_and_logs_match_the_in_memory_record() {
    use crate::Store as _;

    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Failed(3));
        job.ended_ms = Some(4321);
        job.attempt_number = 1;
        job.attempts.push(wrq_runner::AttemptEnd {
            attempt: 0,
            exit_code: Some(124),
            signal: wrq_runner::Signal::None,
            oom_killed: false,
            error: None,
            reason: wrq_runner::EndReason::Exited,
            ran_s: 1,
            started_at: None,
            ended_at: None,
            waited_s: None,
        });
        coordinator.store.save(&coordinator.state).unwrap();
    });
    write_log(
        &fixture.root.path().join("attempts/job-1-1"),
        &[(1, "Stdout", "kept output", true)],
        true,
    );
    let db = rusqlite::Connection::open(fixture.root.path().join("state.sqlite")).unwrap();
    // Make an unchanged copy of the in-memory job the current record, then drop it to force SQL.
    fixture.configure(|coordinator| {
        let _current = coordinator.state.jobs.get_mut("job-1").unwrap();
    });
    let (status, mut legacy) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    let legacy_log = fixture.get("/api/v1/jobs/job-1/log");
    assert_eq!(legacy_log.0, 200);

    fixture.configure(|coordinator| {
        assert!(coordinator.state.jobs.remove("job-1").is_some());
        coordinator.revision += 1;
    });
    let (status, mut keyed) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200, "ended job is present only in the SQLite table");
    let detail: old_job_detail_tests::OldJobDetail = serde_json::from_value(keyed.clone()).unwrap();
    assert_eq!(detail.exit_code, Some(3));
    assert_eq!(detail.ended_at.as_deref(), Some("1970-01-01T00:00:04.321Z"));
    assert_eq!(detail.pool_mode, None);
    assert_eq!(detail.attempts.len(), 1);
    assert_eq!(serde_json::to_value(detail).unwrap(), keyed);
    for value in [&mut legacy, &mut keyed] {
        value.as_object_mut().unwrap().remove("queued_s_ago");
    }
    assert_eq!(keyed, legacy);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log"), legacy_log);
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/attempts/1/log/search").0,
        405
    );
    assert_eq!(fixture.get("/api/v1/jobs/job-1/hold").0, 405);
    assert_eq!(fixture.get("/api/v1/jobs/missing/hold").0, 404);
    assert_eq!(fixture.get("/api/v1/jobs/missing").0, 404);
    let tx = db.unchecked_transaction().unwrap();
    let mut broken = crate::store::ended_job_in_snapshot(&tx, "job-1")
        .unwrap()
        .unwrap();
    broken.id = "broken".into();
    crate::store::save_ended_job(&tx, &broken).unwrap();
    tx.execute(
        "UPDATE ledger_job SET value__submitted_ms='not an integer' WHERE record_id=?1",
        [&broken.id],
    )
    .unwrap();
    tx.commit().unwrap();
    assert_eq!(fixture.get("/api/v1/jobs/broken").0, 500);
}

#[test]
fn ended_http_lists_include_persisted_rows_from_the_ledger() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Failed(3));
        job.ended_ms = Some(4321);
        let mut queued = job.clone();
        queued.phase = wrq_runner::Phase::Queued;
        queued.outcome = None;
        queued.ended_ms = None;
        for id in ["a-active", "z-active"] {
            queued.id = id.into();
            coordinator.state.jobs.insert(id.into(), queued.clone());
        }
        coordinator.save_now(4321, "end list fixture").unwrap();
    });
    let client = "/api/v1/client/ls";
    let (status, before) = fixture.get(client);
    assert_eq!(status, 200);
    let ids: Vec<_> = before["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|job| job["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["a-active", "z-active", "job-1"]);

    // Discard the in-memory copy without saving; the projected row remains in SQLite.
    fixture.configure(|coordinator| {
        coordinator.state.jobs.remove("job-1").unwrap();
    });
    let (status, after) = fixture.get(client);
    assert_eq!(status, 200);
    assert_eq!(after["jobs"], before["jobs"]);
}

#[test]
fn http_stopping_job_says_how_long_it_has_been_stopping() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        coordinator.cancel("job-1", 5000).unwrap();
        // A second cancel keeps the first one's time.
        coordinator.cancel("job-1", 9000).unwrap();
        assert_eq!(coordinator.state.jobs["job-1"].stopping_ms, Some(5000));
        coordinator.state.jobs.get_mut("job-1").unwrap().stopping_ms =
            Some(crate::service::now().saturating_sub(93_000));
    });
    let stopping_s = fixture.get("/api/v1/jobs/job-1").1["stopping_s"]
        .as_u64()
        .unwrap();
    assert!((93..100).contains(&stopping_s), "{stopping_s}");
    let fixture = Fixture::with_state(|_| {});
    assert!(fixture.get("/api/v1/jobs/job-1").1["stopping_s"].is_null());
}

/// A fixture with `job-1` (a container job) and a model job; the model job runs when `running`.
fn model_fixture(running: bool) -> (Fixture, String) {
    fixture_with_model(running, crate::manager_tests::tla_submission())
}

fn fixture_with_model(running: bool, submission: crate::Submission) -> (Fixture, String) {
    let id = submission.id.clone();
    let started = id.clone();
    let fixture = Fixture::with_state(move |coordinator| {
        coordinator.state.ledger.reload(
            wrq_core::HostConfig::parse("[cpus]\ntla=[2,3,4,5]\ngeneral=[0,1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap(),
        );
        let mut submit = Request::new("submit");
        submit.submission = Some(submission);
        coordinator.handle(&submit, 1).unwrap();
        if running {
            coordinator
                .state
                .ledger
                .withdraw(&wrq_core::JobId::new("job-1"));
            coordinator.state.ledger.admit_all();
            coordinator.state.jobs.get_mut(&started).unwrap().phase = wrq_runner::Phase::Running;
        }
    });
    (fixture, id)
}

#[test]
fn http_tla_job_detail_round_trips_the_generated_contract() {
    let mut submission = crate::manager_tests::tla_submission();
    submission.job_file = submission.job_file.replace(
        "['Spec.cfg']",
        "['Other.cfg', {name='Spec.cfg',autosymmetry=false}]",
    );
    let (fixture, id) = fixture_with_model(true, submission);
    let (status, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(status, 200);
    let typed: wrq_api::types::JobDetail = serde_json::from_value(detail.clone()).unwrap();
    assert_eq!(typed.tla.as_ref().unwrap().autosymmetry, Some(false));
    assert_eq!(serde_json::to_value(typed).unwrap(), detail);
    let old: old_job_detail_tests::OldJobDetail = serde_json::from_value(detail.clone()).unwrap();
    let mut old_wire = detail;
    old_wire
        .as_object_mut()
        .unwrap()
        .remove("cpu_reading_reason");
    old_wire["tla"]
        .as_object_mut()
        .unwrap()
        .remove("autosymmetry");
    assert_eq!(serde_json::to_value(old).unwrap(), old_wire);
}

/// The fields of a job record that a control can change.
fn controlled(fixture: &Fixture, id: &str) -> serde_json::Value {
    let job = fixture.get(&format!("/api/v1/jobs/{id}")).1;
    serde_json::json!([
        job["state"],
        job["hold"],
        job["pause_requested"],
        job["position"]
    ])
}

#[test]
fn the_http_controls_call_the_same_operations_as_the_cli() {
    // Two fixtures: the page's endpoints drive one, the CLI's requests drive the other.
    let (page, id) = model_fixture(false);
    let (cli, _) = model_fixture(false);
    let mut hold = Request::new("hold");
    hold.id = Some(id.clone());
    hold.reason = Some("nightly build".into());
    cli.call(hold).unwrap();
    let (status, record) = page.json(
        "POST",
        &format!("/api/v1/jobs/{id}/hold"),
        "{\"reason\":\"nightly build\"}",
    );
    assert_eq!(status, 200);
    assert_eq!(record["state"], "held");
    assert_eq!(record["hold"], "nightly build");
    assert_eq!(controlled(&page, &id), controlled(&cli, &id));
    let mut release = Request::new("release");
    release.id = Some(id.clone());
    cli.call(release).unwrap();
    assert_eq!(
        page.json("POST", &format!("/api/v1/jobs/{id}/release"), "")
            .0,
        200
    );
    assert_eq!(controlled(&page, &id), controlled(&cli, &id));
    assert_eq!(controlled(&page, &id)[0], "queued");

    let (page, id) = model_fixture(true);
    let (cli, _) = model_fixture(true);
    for verb in ["pause", "freeze", "unfreeze"] {
        let mut request = Request::new(verb);
        request.id = Some(id.clone());
        cli.call(request).unwrap();
        let (status, record) = page.json("POST", &format!("/api/v1/jobs/{id}/{verb}"), "");
        assert_eq!(status, 200, "{verb}: {record}");
        assert_eq!(controlled(&page, &id), controlled(&cli, &id), "{verb}");
    }
    assert_eq!(
        page.get(&format!("/api/v1/jobs/{id}")).1["pause_requested"],
        true
    );
    // A frozen job reports it; so does the CLI's record of it.
    assert_eq!(
        page.json("POST", &format!("/api/v1/jobs/{id}/freeze"), "")
            .1["state"],
        "frozen"
    );
}

#[test]
fn http_controls_refuse_a_container_job_and_bad_input_explicitly() {
    let (fixture, id) = model_fixture(false);
    for verb in ["pause", "freeze", "unfreeze", "hold", "release", "resume"] {
        let (status, body) = fixture.json("POST", &format!("/api/v1/jobs/job-1/{verb}"), "");
        assert_eq!(status, 409, "{verb}");
        assert!(body["error"].as_str().unwrap().contains(verb), "{body}");
        assert_eq!(fixture.get("/api/v1/jobs/job-1").1["state"], "queued");
    }
    let cases = [
        ("GET", "hold", "", 405),
        ("POST", "log", "", 405),
        ("PATCH", "freeze", "", 405),
        ("POST", "hold", "{\"why\":1}", 400),
        ("POST", "resume", "{\"size\":\"huge\"}", 400),
        // A queued model job is neither frozen nor paused.
        ("POST", "unfreeze", "", 409),
        ("POST", "pause", "", 409),
        ("POST", "resume", "{\"timeout_secs\":60}", 409),
    ];
    for (method, verb, body, expected) in cases {
        assert_eq!(
            fixture
                .json(method, &format!("/api/v1/jobs/{id}/{verb}"), body)
                .0,
            expected,
            "{method} {verb} {body}"
        );
    }
    assert_eq!(fixture.json("POST", "/api/v1/jobs/missing/hold", "").0, 404);
    assert_eq!(controlled(&fixture, &id)[0], "queued");
}

#[test]
fn http_resume_takes_the_overrides_of_wrq_tla_resume_in_its_body() {
    let id = crate::manager_tests::tla_submission().id;
    let paused = id.clone();
    let fixture = Fixture::with_state(move |coordinator| {
        coordinator.state.ledger.reload(
            wrq_core::HostConfig::parse("[cpus]\ntla=[2,3,4,5,6,7,8,9]\ngeneral=[0,1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap(),
        );
        let mut submit = Request::new("submit");
        submit.submission = Some(crate::manager_tests::tla_submission());
        coordinator.handle(&submit, 1).unwrap();
        coordinator
            .state
            .ledger
            .withdraw(&wrq_core::JobId::new(&paused));
        std::fs::create_dir_all(coordinator.root.join("attempts/checkpoints").join(&paused))
            .unwrap();
        let job = coordinator.state.jobs.get_mut(&paused).unwrap();
        job.phase = wrq_runner::Phase::Paused;
        job.outcome = Some(wrq_runner::Outcome::Paused("paused on request".into()));
        job.checkpoint = Some(wrq_runner::Checkpoint {
            attempt: paused.clone(),
            recovery: wrq_runner::Recovery {
                cpus: 4,
                fingerprint: None,
            },
        });
    });
    let (status, resumed) = fixture.json(
        "POST",
        &format!("/api/v1/jobs/{id}/resume"),
        "{\"size\":\"medium\",\"timeout_secs\":7200,\"memory_mib\":2048}",
    );
    assert_eq!(status, 200, "{resumed}");
    assert_eq!(resumed["state"], "queued");
    assert_eq!(resumed["size"], "medium");
    assert_eq!(resumed["attempt_number"], 1);
    // A second resume is refused: the job is queued again.
    assert_eq!(
        fixture
            .json("POST", &format!("/api/v1/jobs/{id}/resume"), "")
            .0,
        409
    );
}
