#[test]
fn original_selection_survives_status_list_and_wait() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "check".into();
        job.source.worktree = "/original worktree".into();
        job.job_file = "[jobs.check]\nkind='tla'\nspec='Spec'\nsize='big'\npriority=80\ncfgs=[{name='selected.cfg', timeout='42m', autosymmetry=false}, 'other.cfg']".into();
        job.tla = Some(wrq_core::TlaInput {
            configuration: "selected.cfg".into(),
            size: Some(wrq_core::Size::Medium),
            identity: "tlx fixture".into(),
        });
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Cancelled);
    });
    for (url, path) in [
        ("/api/v1/client/status?id=job-1", "/jobs/0"),
        ("/api/v1/client/wait?id=job-1", ""),
    ] {
        let (status, body) = fixture.get(url);
        assert_eq!(status, 200, "{url}: {body}");
        let selection = &body.pointer(path).unwrap()["original_selection"];
        assert_eq!(
            selection["worktree"], "/original worktree",
            "{url}: {selection}"
        );
        assert_eq!(selection["name"], "check");
        assert_eq!(selection["configuration"], "selected.cfg");
        assert_eq!(selection["size"], "big");
        assert_eq!(selection["size_override"], "medium");
        assert_eq!(selection["timeout_secs"], 42 * 60);
        assert_eq!(selection["priority"], 80);
        assert_eq!(selection["autosymmetry"], false);
        assert_eq!(selection["engine"], "tlx");
    }
    let (status, list) = fixture.get("/api/v1/client/ls?id=job-1");
    assert_eq!(status, 200);
    assert!(list["jobs"][0].get("original_selection").is_none());
    let (status, _, bytes) = fixture.raw_with_headers(
        "GET",
        "/api/v1/client/replay?id=job-1&seq=0&offset=0",
        "wrq-verdict-only: 1\r\n",
    );
    assert_eq!(status, 200);
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        body["wait_job"]["job"]["original_selection"]["configuration"],
        "selected.cfg"
    );
    assert_eq!(body["wait_job"]["job"]["job_file"], "");
}

#[test]
fn original_selection_is_not_replaced_by_a_scoped_alias() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "original".into();
        job.source.worktree = "/original".into();
        job.job_file = "[jobs.original]\nkind='quint'\nmodel='Model.qnt'\nmodule='Model'\ninit='init'\nstep='step'\ninvariants=['safe']\nengine='tlc'".into();
        job.tla = Some(wrq_core::TlaInput {
            configuration: "models/Model.qnt".into(),
            size: None,
            identity: "tlx fixture".into(),
        });
        let mut alias = job.source.clone();
        alias.worktree = "/alias".into();
        job.references.push(crate::JobReference {
            source: alias,
            name: "different-name".into(),
            submitted_ms: Some(123),
        });
        job.phase = wrq_runner::Phase::Paused;
        job.outcome = Some(wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
            wrq_runner::PauseKind::ResumeFailed,
            "after resume failed; checkpoint fixture",
        )));
    });
    for url in [
        "/api/v1/client/status?id=job-1&worktree=%2Falias",
        "/api/v1/client/ls?id=job-1&worktree=%2Falias",
    ] {
        let (status, body) = fixture.get(url);
        assert_eq!(status, 200, "{url}: {body}");
        let row = &body["jobs"][0];
        assert_eq!(row["name"], "different-name");
        assert_eq!(row["source"]["worktree"], "/alias");
        let selection = &row["original_selection"];
        assert_eq!(selection["name"], "original");
        assert_eq!(selection["worktree"], "/original");
        assert_eq!(selection["configuration"], "models/Model.qnt");
        assert_eq!(selection["invariants"], serde_json::json!(["safe"]));
        assert_eq!(selection["engine"], "tlc");
        let who = if url.contains("/status?") {
            let copy: crate::Job = serde_json::from_value(row.clone()).unwrap();
            let Some(wrq_runner::Outcome::Paused(pause)) = &copy.outcome else {
                panic!("expected paused job: {row}");
            };
            copy.pause_next_steps(pause)[1].clone()
        } else {
            row["next_steps"][1].as_str().unwrap().to_owned()
        };
        assert_eq!(who, "Who: the job owner, from /original.");
    }
}

#[test]
fn original_selection_preserves_test_args_and_omits_missing_declarations() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "test".into();
        job.job_file = "[jobs.test]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5m'\ncompose='compose.yml'\nservice='job'".into();
        job.args = vec!["test(first | second)".into()];
        let mut missing = job.clone();
        missing.job_file.clear();
        missing.id = "missing-declaration".into();
        coordinator.state.jobs.insert(missing.id.clone(), missing);
    });
    let (status, reply) = fixture.get("/api/v1/client/ls?id=job-1");
    assert_eq!(status, 200);
    let selection = &reply["jobs"][0]["original_selection"];
    assert_eq!(selection["kind"], "container");
    assert_eq!(
        selection["args"],
        serde_json::json!(["test(first | second)"])
    );
    assert_eq!(selection["timeout_secs"], 300);
    let (_, old) = fixture.get("/api/v1/client/ls?id=missing-declaration");
    assert!(old["jobs"][0].get("original_selection").is_none());
}

fn replacement_fixture(size: wrq_core::Size) -> (Fixture, String) {
    let mut submission = crate::manager_tests::tla_submission();
    submission
        .job_file
        .push_str("\npriority=80\ntimeout='42m'\nautosymmetry=false\nrerun_on_loss=true");
    let id = submission.id.clone();
    let fixture = Fixture::with_state(move |coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse(
            "[cpus]\ntla=[0,1,2,3,4,5,6,7]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'",
        ).unwrap());
        let job = coordinator.submit(&submission, 0).unwrap();
        coordinator
            .state
            .ledger
            .withdraw(&wrq_core::JobId::new(&job.id));
        let job = coordinator.state.jobs.get_mut(&job.id).unwrap();
        job.phase = wrq_runner::Phase::Paused;
        job.size = Some(size);
        job.outcome = Some(wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
            wrq_runner::PauseKind::ResumeFailed,
            "after resume failed; checkpoint fixture",
        )));
        job.checkpoint = Some(wrq_runner::Checkpoint {
            attempt: "fixture".into(),
            recovery: wrq_runner::Recovery {
                cpus: 4,
                fingerprint: None,
            },
        });
        let mut alias = job.source.clone();
        alias.worktree = "/alias".into();
        job.references.push(crate::JobReference {
            source: alias,
            name: "other-model".into(),
            submitted_ms: Some(1),
        });
    });
    (fixture, id)
}

#[test]
fn paused_replacement_is_rendered_and_starts_fresh_from_the_saved_declaration() {
    let (fixture, id) = replacement_fixture(wrq_core::Size::Big);
    let command = format!("wrq submit --from {id} --size medium");
    let (_, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
    let (_, list) = fixture.get(&format!("/api/v1/client/ls?id={id}&worktree=%2Falias"));
    let (_, status) = fixture.get(&format!("/api/v1/client/status?id={id}&worktree=%2Falias"));
    let (_, wait) = fixture.get(&format!("/api/v1/client/replay?id={id}&seq=0&offset=0"));
    assert_eq!(detail["next_steps"][2], command);
    assert_eq!(detail["next_steps"], list["jobs"][0]["next_steps"]);
    assert_eq!(detail["next_steps"], status["jobs"][0]["next_steps"]);
    assert_eq!(detail["next_steps"], wait["wait_job"]["job"]["next_steps"]);
    assert!(detail["next_steps"][0]
        .as_str()
        .unwrap()
        .contains(&format!("or cancel it: `wrq cancel {id}`")));

    let (code, reply) = fixture.json(
        "POST",
        &format!("/api/v1/client/submit-from?id={id}&worktree=%2Falias&size=medium"),
        "",
    );
    assert_eq!(code, 200, "{reply}");
    let job = &reply["jobs"][0];
    assert_eq!(job["id"], id);
    assert_eq!(job["attempt_number"], 1);
    assert_eq!(job["phase"], "Queued");
    assert!(job["checkpoint"].is_null());
    assert!(job["resume"].is_null());
    assert_eq!(job["source"]["worktree"], "/a");
    assert_eq!(job["name"], "model");
    assert_eq!(job["tla"]["configuration"], "Spec.cfg");
    assert_eq!(job["size"], "Medium");
    assert_eq!(job["priority"], 80);
    assert_eq!(job["tree"], status["jobs"][0]["tree"]);
    let mut status = Request::new("status");
    status.id = Some(id);
    assert!(fixture.call(status).unwrap().jobs[0].rerun_on_loss);
}

#[test]
fn paused_replacement_refused_keeps_the_old_job_and_checkpoint() {
    let (fixture, id) = replacement_fixture(wrq_core::Size::Big);
    fixture.configure(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse(
            "[cpus]\ntla=[0,1,2,3,4,5,6,7]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='different'",
        ).unwrap());
    });
    for (worktree, size, reason) in [
        ("%2Fother", "medium", "belongs to worktree"),
        ("%2Fa", "big", "smaller size"),
        ("%2Fa", "medium", "engine identity differs"),
    ] {
        let (code, reply) = fixture.json(
            "POST",
            &format!("/api/v1/client/submit-from?id={id}&worktree={worktree}&size={size}"),
            "",
        );
        assert_ne!(code, 200);
        assert!(
            reply["error"]
                .as_str()
                .is_some_and(|error| error.contains(reason)),
            "{reply}"
        );
    }
    fixture.configure(move |coordinator| {
        let job = &coordinator.state.jobs[&id];
        assert_eq!(job.phase, wrq_runner::Phase::Paused);
        assert!(job.checkpoint.is_some());
        assert_eq!(job.attempt_number, 0);
    });
}

#[test]
fn paused_replacement_accepts_an_ended_model_with_retained_inputs() {
    let (fixture, id) = replacement_fixture(wrq_core::Size::Medium);
    let mut cancel = Request::new("cancel");
    cancel.id = Some(id.clone());
    cancel.worktree = Some("/a".into());
    assert_eq!(
        fixture.call(cancel).unwrap().jobs[0].phase,
        wrq_runner::Phase::Ended
    );
    let (code, reply) = fixture.json(
        "POST",
        &format!("/api/v1/client/submit-from?id={id}&worktree=%2Fa&size=small"),
        "",
    );
    assert_eq!(code, 200, "{reply}");
    assert_eq!(reply["jobs"][0]["phase"], "Queued");
    assert_eq!(reply["jobs"][0]["attempt_number"], 1);
}

#[test]
fn paused_replacement_missing_inputs_offers_only_cancellation() {
    let (fixture, id) = replacement_fixture(wrq_core::Size::Medium);
    let missing = id.clone();
    fixture.configure(move |coordinator| {
        let job = &coordinator.state.jobs[&missing];
        std::fs::remove_file(job.tree.with_extension("tar.gz")).unwrap();
    });
    let (_, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(detail["next_steps"][2], format!("wrq cancel {id}"));
    let (code, reply) = fixture.json(
        "POST",
        &format!("/api/v1/client/submit-from?id={id}&worktree=%2Fa&size=small"),
        "",
    );
    assert_ne!(code, 200);
    let reason = reply["error"].as_str().unwrap();
    assert!(
        reason.contains("stored model archive is unavailable"),
        "{reason}"
    );
    assert!(reason.contains("retention.archives"), "{reason}");
    fixture.configure(move |coordinator| {
        let job = &coordinator.state.jobs[&id];
        assert_eq!(job.phase, wrq_runner::Phase::Paused);
        assert!(job.checkpoint.is_some());
    });
}
