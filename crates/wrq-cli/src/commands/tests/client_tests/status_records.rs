#[test]
fn status_shows_the_observed_forgejo_refusal() {
    assert_eq!(
        crate::client::forgejo_note(
            "HTTP 403: token lacks read:repository: CI project names rely on one-job logs"
        ),
        "wrq: forgejo: HTTP 403: token lacks read:repository: CI project names rely on one-job logs"
    );
}

#[test]
fn status_and_ls_show_forgejo_source_and_pending_fallback() {
    let mut job = job_with("Queued", &serde_json::json!(null));
    job.id = "ci-12345678".into();
    job.name = "gate".into();
    job.forgejo = Some(wrq_manager::ForgejoSource {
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
        run_url: None,
        title: None,
        workflow_id: None,
        actor: Some("pusher".into()),
        event: Some("push".into()),
        resolved_repository: true,
    });
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(
        text,
        "ci-12345678 gate Queued forgejo team/demo @ 3a4b5c6d · run 2739 (main) · actor pusher · event push\n"
    );
    let source = job.forgejo.as_mut().unwrap();
    source.forge_name = Some("internal".into());
    source.project = "repo-2".into();
    source.commit = None;
    source.run = None;
    source.r#ref = None;
    source.resolved_repository = false;
    source.actor = None;
    source.event = None;
    let mut out = Vec::new();
    write_jobs(&[job], false, &mut out).unwrap();
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("forgejo internal: repo-2 · actor (unverified) · event (unknown)"));
}

#[test]
fn status_shows_the_recorded_owner() {
    let mut job = job_with("Running", &serde_json::json!(null));
    job.source.owner = Some("guest".into());
    let mut out = Vec::new();
    write_jobs_detail(&[job], false, true, &mut out).unwrap();
    assert!(String::from_utf8(out).unwrap().contains("owner=\"guest\""));
}

#[test]
fn ended_status_and_ls_show_written_bytes() {
    for (bytes, text) in [
        (Some(1_610_612_736), "1.5 GiB"),
        (Some(0), "0 B"),
        (None, "unknown"),
    ] {
        let mut job = job_with("Ended", &serde_json::json!(null));
        job.written_bytes = bytes;
        for full in [false, true] {
            let mut out = Vec::new();
            write_jobs_detail(std::slice::from_ref(&job), false, full, &mut out).unwrap();
            assert_eq!(
                String::from_utf8(out).unwrap(),
                format!("abc model Ended test /a written {text}\n")
            );
        }
        let value = serde_json::to_value(&job).unwrap();
        assert_eq!(
            value
                .get("written_bytes")
                .and_then(serde_json::Value::as_u64),
            bytes
        );
    }
    let job = job_with("Running", &serde_json::json!(null));
    let mut out = Vec::new();
    write_jobs_detail(&[job], false, true, &mut out).unwrap();
    assert!(String::from_utf8(out).unwrap().contains("written unknown"));
}

#[test]
fn stale_cpu_reading_is_unavailable_in_status_text_and_json() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["meter"]["used_at"] = "1970-01-01T00:00:10.000Z".into();
    let stale: wrq_manager::Job = serde_json::from_value(value.clone()).unwrap();
    let mut missing = value.clone();
    missing.as_object_mut().unwrap().remove("meter");
    let missing: wrq_manager::Job = serde_json::from_value(missing).unwrap();
    let now = u64::try_from(std::time::UNIX_EPOCH.elapsed().unwrap().as_millis()).unwrap();
    value["meter"]["used_at"] = wrq_core::UnixMillis::from_millis(now).to_utc_text().unwrap().into();
    let fresh: wrq_manager::Job = serde_json::from_value(value.clone()).unwrap();
    value["attempt"] = serde_json::json!({"last_output_at":null});
    let mut response = serde_json::json!({"jobs":[value]});
    crate::http_reads::expand_listing(&mut response);
    let mut partial: wrq_manager::Job =
        serde_json::from_value(response["jobs"][0].clone()).unwrap();
    let usage = &mut partial.attempt.as_mut().unwrap().usage;
    usage.cpu_reading_partial = true;
    usage.cpu_reading_reason =
        Some("container workflow has no CPU rate: CPU counter unavailable".into());
    let mut out = Vec::new();
    write_jobs_detail(std::slice::from_ref(&stale), false, true, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("CPU: no reading, last "), "{text}");
    assert!(text.contains(" s ago"), "{text}");

    let mut out = Vec::new();
    write_jobs_detail(std::slice::from_ref(&partial), false, true, &mut out).unwrap();
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("CPU: partial reading: container workflow"));

    let mut missed = partial.clone();
    let usage = &mut missed.attempt.as_mut().unwrap().usage;
    usage.cpu_reading_partial = false;
    usage.cpu_reading_reason = Some("read timed out".into());
    let mut out = Vec::new();
    write_jobs_detail(std::slice::from_ref(&missed), false, true, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.contains("read timed out") && !text.contains("no reading"),
        "{text}"
    );

    let mut out = Vec::new();
    write_jobs_detail(
        &[stale, fresh, missing, partial, missed],
        true,
        true,
        &mut out,
    )
    .unwrap();
    let values: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert!(values[0].get("meter").is_none(), "{values}");
    assert_eq!(
        values[0]["cpu_reading_reason"],
        "sampler has not reported a recent reading"
    );
    assert!(values[0]["cpu_reading_age_s"].as_u64().unwrap() > 40);
    assert!(values[1]["meter"]["used_at"].as_str().and_then(wrq_core::UnixMillis::from_utc_text).unwrap().as_millis() > 0);
    assert!(values[2].get("meter").is_none());
    assert!(values[2].get("cpu_reading_age_s").is_none());
    assert_eq!(values[3]["cpu_reading_partial"], true);
    assert!(values[3].get("meter").is_some());
    assert!(values[4].get("meter").is_some());
    serde_json::from_slice::<Vec<wrq_manager::Job>>(&out).unwrap();
}

#[test]
fn running_status_and_ls_show_scratch_directory() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["attempt"] = serde_json::json!({"last_output_at": null, "scratch_dir": "/srv/ci/scratch/instance/project/job"});
    let mut response = serde_json::json!({"jobs":[value]});
    crate::http_reads::expand_listing(&mut response);
    let job: wrq_manager::Job = serde_json::from_value(response["jobs"][0].clone()).unwrap();
    for full in [false, true] {
        let mut out = Vec::new();
        write_jobs_detail(std::slice::from_ref(&job), false, full, &mut out).unwrap();
        assert!(String::from_utf8(out)
            .unwrap()
            .contains("scratch=/srv/ci/scratch/instance/project/job"));
    }
    let mut without = job;
    without.attempt.as_mut().unwrap().scratch_dir = None;
    let mut out = Vec::new();
    write_jobs_detail(&[without], false, false, &mut out).unwrap();
    assert!(!String::from_utf8(out).unwrap().contains("scratch="));
}

#[test]
fn running_status_and_ls_show_live_written_bytes() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["attempt"] = serde_json::json!({"last_output_at": null, "written_bytes": 104_857_600});
    let mut response = serde_json::json!({"jobs":[value]});
    crate::http_reads::expand_listing(&mut response);
    let job: wrq_manager::Job = serde_json::from_value(response["jobs"][0].clone()).unwrap();
    for full in [false, true] {
        let mut out = Vec::new();
        write_jobs_detail(std::slice::from_ref(&job), false, full, &mut out).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("written 100 MiB"));
    }
    assert_eq!(
        serde_json::to_value(job).unwrap()["attempt"]["usage"]["written_bytes"],
        104_857_600
    );
}

#[test]
fn ls_waiting_sentence_comes_from_server() {
    let mut job = job_with("Queued", &serde_json::json!(null));
    job.waiting = Some(vec![wrq_manager::ClientWaiting {
        host: "host".into(),
        numbers: None,
        short: "needs 8 CPUs; 0 free of 16 general; — no cap".into(),
        full: "full sentence".into(),
        truncated: false,
    }]);
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Queued test /a - host: full sentence\n"
    );
    let mut out = Vec::new();
    write_jobs_detail(&[job], false, true, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Queued test /a - host: full sentence\n"
    );
}

#[test]
fn client_shows_compact_queue_reason_once() {
    let mut job = job_with("Queued", &serde_json::json!(null));
    let reason = "reserving: needs 8, best pool has 7.8 CPUs (tests pool)";
    job.progress = Some(wrq_manager::Progress {
        position: Some(1),
        waiting_for: Some(format!("{reason} on host")),
        ..Default::default()
    });
    job.waiting = Some(vec![wrq_manager::ClientWaiting {
        host: "host".into(),
        numbers: None,
        short: reason.into(),
        full: format!("#1 of 2; {reason}"),
        truncated: false,
    }]);
    let output = |job: &wrq_manager::Job| {
        let mut out = Vec::new();
        write_jobs_detail(std::slice::from_ref(job), false, true, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    };
    let out = output(&job);
    assert_eq!(out.matches(reason).count(), 1, "{out}");

    let second = "needs 8, best pool has 5.5 CPUs (lent pool); lent pool: settling";
    job.waiting
        .as_mut()
        .unwrap()
        .push(wrq_manager::ClientWaiting {
            host: "second".into(),
            full: format!("#1 of 2; {second}"),
            short: second.into(),
            numbers: None,
            truncated: false,
        });
    let both = format!("{reason} on host; {second} on second");
    job.progress.as_mut().unwrap().waiting_for = Some(both.clone());
    let out = output(&job);
    assert_eq!(out.matches(reason).count(), 1, "{out}");
    assert_eq!(out.matches(second).count(), 1, "{out}");

    let note = "start not confirmed after 120 s";
    job.progress.as_mut().unwrap().waiting_for = Some(format!("{both}; {note}"));
    let out = output(&job);
    assert!(out.contains(note), "{out}");
    assert_eq!(out.matches(reason).count(), 1, "{out}");
    assert_eq!(out.matches(second).count(), 1, "{out}");

    let unmatched = "earlier queued job on host";
    for tail in [String::new(), format!("; {note}")] {
        job.progress.as_mut().unwrap().waiting_for =
            Some(format!("{unmatched}; {second} on second{tail}"));
        let out = output(&job);
        assert!(out.contains(&format!("{unmatched}{tail} - host:")), "{out}");
        assert_eq!(out.matches(second).count(), 1, "{out}");
    }
}

#[test]
fn client_waiting_history_overdue_and_truncation_are_rendered_verbatim() {
    let mut job = job_with("Queued", &serde_json::json!(null));
    job.waiting = Some(vec![wrq_manager::ClientWaiting { host: "host".into(), numbers: None, short: "needs 8 CPUs; expected start in about 0s (estimate from the last 20 runs of gate: median 9m40s)".into(), full: "needs 8 CPUs; expected start in about 0s; the first is past its typical end by 5m10s".into(), truncated: true }]);
    job.waiting_truncated = true;
    let expected =
        "needs 8 CPUs; expected start in about 0s; the first is past its typical end by 5m10s";
    for full in [false, true] {
        let mut out = Vec::new();
        write_jobs_detail(std::slice::from_ref(&job), false, full, &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), format!("abc model Queued test /a - host: {expected} [truncated] - waiting details truncated\n"));
    }
}

#[test]
fn privileged_status_names_services_in_text_and_json() {
    let mut job: wrq_manager::Job = serde_json::from_value(serde_json::json!({
        "id":"job-1", "name":"gate", "source":{"project":"test", "worktree":"/a", "agent":null},
        "job_file":"", "args":[], "tree":"", "phase":"Queued", "outcome":null,
        "submitted_at":"1970-01-01T00:00:00.000Z", "cpu_ids":[], "attempt":null, "fault":null, "lease_until":"1970-01-01T00:00:00.000Z"
    }))
    .unwrap();
    for services in [vec![], vec!["job".to_owned(), "db".to_owned()]] {
        job.privileged_services = services.clone();
        let mut out = Vec::new();
        write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            if services.is_empty() {
                "job-1 gate Queued test /a\n"
            } else {
                "job-1 gate Queued test /a privileged=job,db\n"
            }
        );
        let mut out = Vec::new();
        write_jobs(std::slice::from_ref(&job), true, &mut out).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(json[0]["privileged_services"], serde_json::json!(services));
    }
}

fn job_with(phase: &str, progress: &serde_json::Value) -> wrq_manager::Job {
    serde_json::from_value(serde_json::json!({
        "id":"abc", "name":"model", "source":{"project":"test", "worktree":"/a", "agent":null},
        "job_file":"", "args":[], "tree":"", "phase":phase, "outcome":null,
        "submitted_at":"1970-01-01T00:00:00.000Z", "cpu_ids":[], "attempt":null, "fault":null, "lease_until":"1970-01-01T00:00:00.000Z",
        "progress":progress
    }))
    .unwrap()
}
