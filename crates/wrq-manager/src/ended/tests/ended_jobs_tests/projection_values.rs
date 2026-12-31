fn history_job(base: &crate::Job, n: u64, outcome: Option<&Outcome>) -> crate::Job {
    use serde_json::json;
    let mut job = base.clone();
    job.id = format!("history-{n:04}");
    job.submitted_ms = n;
    job.ended_ms = n.is_multiple_of(2).then_some(n + 2000);
    job.outcome = match outcome {
        Some(Outcome::Failed(_)) => Some(Outcome::Failed(-i32::try_from(n).unwrap())),
        other => other.cloned(),
    };
    if n % 4 == 1 {
        job.job_file =
            "[jobs.gate]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']\nsize='medium'\npriority=12"
                .into();
        job.expectation = Some(wrq_core::Expectation::Fail("deadlock".into()));
    } else if n % 4 == 3 {
        job.job_file = "[jobs.gate]\nkind='quint'\nmodel='Model.qnt'\nmodule='Model'\ninit='init'\nstep='step'\ninvariants=['safe']\nsize='big'\npriority=13".into();
    }
    if n == 1 {
        job.job_file.push_str("\nengine='tlc'");
        job.tla = Some(wrq_core::TlaInput {
            configuration: "Spec.cfg".into(),
            size: None,
            identity: "fixture".into(),
        });
        job.checkpoint = Some(wrq_runner::Checkpoint {
            attempt: job.id.clone(),
            recovery: wrq_runner::Recovery {
                cpus: 11,
                fingerprint: None,
            },
        });
    }
    if n <= 1 {
        job.ci = Some(serde_json::from_value(json!({"repository":"org/repo","image":"test:ci",
            "command":[],"working_dir":"/work","config_file":"config.yml","registration_file":"",
            "registration_secret":(n == 0).then_some("named-fixture"),"mounts":[],"cpus":2,"memory_mib":64,
            "priority":1,"timeout":{"secs":60,"nanos":0},"ci_cap_secs":50,"memory":"64MiB"})).unwrap());
    }
    job.source.agent = Some(format!("agent-{n}"));
    job.source.owner = Some(format!("owner-{n}"));
    job.source.repository = Some("source-repository".into());
    job.references = (0..2)
        .filter(|_| n % 13 < 2)
        .map(|i| crate::JobReference {
            source: crate::Source {
                worktree: "/other/tree".into(),
                ..job.source.clone()
            },
            name: format!("alias-{i}"),
            submitted_ms: (i != 0).then_some(n + i),
        })
        .collect();
    if n % 11 < 3 {
        job.privileged_services = vec!["prepare".into(), "run".into()];
    }
    job.written_bytes = Some(n + 33);
    job.log_bytes = Some(n + 38);
    job.meter.cpu_ms = n * 19;
    job.meter.mem_mib_ms = if n == 6 { u64::MAX } else { n * 23 };
    job.meter.used_at_ms = n;
    if n % 7 < 3 {
        job.meter.waits = vec![crate::meter::Wait {
            from_ms: n,
            to_ms: n + 11,
            memory: n.is_multiple_of(2),
        }];
    }
    if n % 13 < 2 {
        let mut a =
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(&job.id, 0, &[]));
        a.started_ms = n + 500;
        a.ended_ms = Some(n + 1500);
        a.host = "attempt-host".into();
        a.scratch_dir = Some("/scratch/path".into());
        a.last_output_at = Some(wrq_core::UnixMillis::from_millis(n + 520));
        a.usage.written_bytes = Some(n + 40);
        a.usage.peak_cpu_millis = n + 23;
        a.usage.peak_memory = n + 50;
        a.usage.container_count = Some(2);
        a.log_lines = Some(21);
        a.overload_freeze = (n == 0).then_some(wrq_runner::FreezeTime {
            total_ms: 17,
            ..wrq_runner::FreezeTime::default()
        });
        a.diagnostics = vec!["supervisor failure: detail".into()];
        a.series = vec![crate::ResourceSample {
            timestamp_ms: n + 540,
            cpu_millis: n + 15,
            memory: 15,
            containers: BTreeMap::new(),
        }];
        a.cpu_history.points = vec![(n + 510, 25), (n + 520, 30)];
        let mut level = crate::level_facts_tests::record("level", 1);
        level.resources.memory_peak = Some(n + 100);
        a.level_series.push(level);
        job.attempt = Some(a);
    }
    if n.is_multiple_of(11) {
        job.admitted = Some(serde_json::from_value(json!({"cpus":4,"memory_mib":32,"cap_secs":50,
            "disk_cap_mib":64,"cpu_rounded_from":3,"cpu_rounding":"whole cores","pool_size":8,"pool_lent":n.is_multiple_of(22)})).unwrap());
        job.cpu_ids = vec![3, 5];
        job.platforms = Some(vec!["linux/amd64".into()]);
        job.resume = Some(crate::Resume {
            size: None,
            timeout_secs: Some(43),
            memory_mib: Some(36),
        });
        job.attempt_number = 2;
        job.attempt_lines = Some(3);
        job.prior_running_ms = n + 14;
        job.attempts = ["Exited", "Cap", "Paused", "StoppedByWrq", "Cancelled", "Recovered"].iter().enumerate().map(|(i, reason)|
            serde_json::from_value(json!({"attempt":i,"exit_code":-1,"signal":match i { 0 => json!({"Named":"SIGTERM"}), 1 => json!("None"), _ => json!("Unknown") },
                "oom_killed":false,"error":"attempt error","reason":reason,"ran_s":30,"started_at":wrq_core::UnixMillis::from_millis(n).to_utc_text().unwrap(),"ended_at":wrq_core::UnixMillis::from_millis(n+30).to_utc_text().unwrap(),"waited_s":25})).unwrap()).collect();
    }
    if n.is_multiple_of(7) {
        job.forgejo = Some(serde_json::from_value(json!({"forge":"forgejo","forge_name":"ci-forge","repo_id":3,
            "run_id":4,"project":"owner/repo","commit":"abc","run":5,"ref":"topic","branch":"main","branch_checked":true,
            "run_url":"https://forge.invalid/run/4","title":"Run title","workflow_id":"workflow","actor":"actor","event":"push",
            "resolved_repository":true})).unwrap());
        job.priority = Some(-4);
        job.held = Some("held".into());
        job.frozen = true;
        job.pause_requested = true;
        job.contact = wrq_core::JobContact::LostContact { since_ms: n + 99 };
        job.grace_left_secs = Some(13);
        job.image_build_warning = Some("image warning".into());
        job.fault = Some("fault".into());
        job.manager_note = Some("manager note".into());
        job.lease_expired = true;
    } else if n % 7 == 1 {
        job.contact = wrq_core::JobContact::HostLost;
    }
    job
}

fn parent_values(job: &crate::Job) -> BTreeMap<String, serde_json::Value> {
    use serde_json::json;
    let full = crate::db_records::to_value(job).unwrap();
    let attempt = job.attempt.as_ref();
    let stats_end = job
        .ended_ms
        .or_else(|| attempt.and_then(|a| a.ended_ms))
        .unwrap_or(job.submitted_ms);
    let (kind, memory, cpus, priority, model, size) = match job.submitted_ms % 4 {
        1 => ("tla", None, None, Some(12), Some("Spec"), Some("medium")),
        3 => ("quint", None, None, Some(13), Some("Model"), Some("big")),
        _ => ("container", Some(128_u64 << 20), Some(1), None, None, None),
    };
    let (outcome, counted, exit, error, pause_kind, pause_text) = match &job.outcome {
        Some(Outcome::Failed(code)) => (
            Some("failed"),
            Some("failed"),
            Some(*code),
            None,
            None,
            None,
        ),
        Some(Outcome::Paused(pause)) => (
            Some("paused"),
            Some("at_cap"),
            None,
            None,
            Some("cap"),
            Some(&pause.text),
        ),
        Some(Outcome::Error(error)) => {
            (Some("error"), Some("error"), None, Some(error), None, None)
        }
        other => {
            let text = match other {
                Some(Outcome::Passed) => Some("passed"),
                Some(Outcome::Cancelled) => Some("cancelled"),
                Some(Outcome::Unexpected) => Some("unexpected"),
                Some(Outcome::Oom) => Some("oom"),
                Some(Outcome::Timeout) => Some("timeout"),
                _ => None,
            };
            (text, text, None, None, None, None)
        }
    };
    let mut values: BTreeMap<String, _> = serde_json::from_value(json!({
        "id": job.id, "name": job.name, "kind": kind, "outcome": outcome, "counted_outcome": counted,
        "exit_code": exit, "outcome_error": error, "pause_kind": pause_kind, "pause_text": pause_text,
        "ended_ms": stats_end, "stats_end_ms": stats_end, "actual_ended_ms": job.ended_ms,
        "cursor_ms": job.ended_ms.unwrap_or(job.submitted_ms), "selected_host": job.host,
        "host": attempt.map(|_| "attempt-host").or(job.host.as_deref()),
        "cpus": job.admitted.as_ref().map(|_| 4).or(cpus),
        "memory_bytes": job.admitted.as_ref().map(|_| 32_u64 << 20).or(attempt.map(|_| 1024)).or(memory),
        "declared_memory_bytes": memory, "declared_cpus": cpus, "declared_priority": priority,
        "model_spec": model, "model_size": size, "checkpoint_cpus": job.checkpoint.as_ref().map(|c| c.recovery.cpus),
        "expected": (model == Some("Spec") && outcome == Some("passed")).then_some("a deadlock is reached"),
        "main_service": "", "has_platforms": i64::from(job.platforms.is_some()),
        "contact": match job.contact { wrq_core::JobContact::HostLost => "host_lost", wrq_core::JobContact::Running => "running", _ => "lost_contact" },
        "contact_since_ms": full.pointer("/contact/LostContact/since_ms"),
    })).unwrap();
    values.extend(serde_json::from_value::<BTreeMap<String, _>>(json!({
        "is_ci": i64::from(job.ci.is_some()),
        "ci_uses_registration_secret": i64::from(full.pointer("/ci/registration_secret").is_some_and(serde_json::Value::is_string)),
        "attempt_overload_freeze": i64::from(attempt.is_some_and(|a| a.overload_freeze.is_some())),
        "attempt_frozen": attempt.map(|a| i64::from(a.frozen)),
        "attempt_runner_instance": full.pointer("/attempt/runner_instance"),
        "attempt_pause_requested": attempt.map(|a| i64::from(a.pause_requested)),
        "attempt_oom_reason": full.pointer("/attempt/oom_reason"),
        "run_id": full.pointer("/run/id"),
        "run_started_ms": full.pointer("/run/started_ms"),
        "run_paused_ms": full.pointer("/run/paused_ms"),
        "run_spec_hash": full.pointer("/run/spec_hash"),
        "run_config_hash": full.pointer("/run/config_hash"),
        "checkpoint_attempt": full.pointer("/checkpoint/attempt"),
        "checkpoint_recovery_cpus": full.pointer("/checkpoint/recovery/cpus"),
        "checkpoint_fingerprint": full.pointer("/checkpoint/recovery/fingerprint"),
        "checkpoint_bytes": full.pointer("/checkpoint_bytes"),
        "has_resume": i64::from(job.resume.is_some()),
        "resume_size": job.resume.as_ref().and_then(|r| r.size).map(wrq_core::Size::name),
        "archive_sha256": job.archive_sha256,
        "source_tree_sha256": job.source_tree_sha256,
        "freeze_since_ms": full.pointer("/attempt/overload_freeze/since_ms"),
        "freeze_total_ms": full.pointer("/attempt/overload_freeze/total_ms"),
        "freeze_last_unfreeze_ms": full.pointer("/attempt/overload_freeze/last_unfreeze_ms"),
        "freeze_control_revision": full.pointer("/attempt/overload_freeze/control_revision"),
        "attempt_container_count": full.pointer("/attempt/usage/container_count"),
        "has_progress": i64::from(job.progress.is_some()),
        "progress_position": full.pointer("/progress/position"),
        "progress_waiting_for": full.pointer("/progress/waiting_for"),
        "pool_lent": job.admitted.as_ref().map(|grant| i64::from(grant.pool_lent)),
        "attempt_written_bytes": full.pointer("/attempt/usage/written_bytes"),
        "peak_memory_bytes": attempt.map(|_| job.submitted_ms + 100),
        "peak_cpu_millis": full.pointer("/attempt/usage/peak_cpu_millis"),
        "first_attempt": i64::from(job.attempt_number == 0), "metered": i64::from(job.submitted_ms > 0),
        "lease_expired": i64::from(job.lease_expired),
    })).unwrap());
    for name in [
        "submitted_ms",
        "priority",
        "held",
        "frozen",
        "pause_requested",
        "grace_left_secs",
        "image_build_warning",
        "fault",
        "manager_note",
        "written_bytes",
        "log_bytes",
        "attempt_number",
        "attempt_lines",
        "prior_running_ms",
    ] {
        values.insert(name.to_owned(), sql_json(&full[name]));
    }
    for (part, prefix, fields) in [
        ("source", "", "project worktree branch"),
        ("source", "source_", "agent owner repository"),
        ("forgejo", "forge_", "name repo_id run_id project commit run ref branch branch_checked run_url title workflow_id actor event resolved_repository"),
        ("admitted", "admitted_", "cpus memory_mib cap_secs disk_cap_mib"),
        ("admitted", "", "cpu_rounded_from cpu_rounding pool_size"),
        ("resume", "resume_", "memory_mib timeout_secs"),
        ("attempt", "attempt_", "host started_ms ended_ms timeout_ms last_output_ms scratch_dir memory_limit log_lines"),
        ("meter", "meter_", "cpu_ms mem_mib_ms used_at_ms noted_ms"),
    ] {
        for field in fields.split_whitespace() {
            let source = if part == "forgejo" && field == "name" { "forge_name" } else { field };
            values.insert(format!("{prefix}{field}"), sql_json(&full[part][source]));
        }
    }
    values.insert("forge".into(), full["forgejo"]["forge"].clone());
    values
}

fn sql_json(value: &serde_json::Value) -> serde_json::Value {
    value
        .as_bool()
        .map_or_else(|| value.clone(), |b| i64::from(b).into())
}

fn sql_value(value: rusqlite::types::ValueRef<'_>) -> serde_json::Value {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(n) => n.into(),
        ValueRef::Text(s) => std::str::from_utf8(s).unwrap().into(),
        ValueRef::Blob(bytes) => u64::from_be_bytes(bytes.try_into().unwrap()).into(),
        ValueRef::Real(n) => panic!("unexpected REAL {n}"),
    }
}

fn child_rows(db: &Connection, sql: &str, id: &str) -> Vec<serde_json::Value> {
    let mut query = db.prepare_cached(sql).unwrap();
    let n = query.column_count();
    query
        .query_map([id], |row| {
            Ok((0..n).map(|i| sql_value(row.get_ref(i).unwrap())).collect())
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn assert_children(db: &Connection, job: &crate::Job) {
    use serde_json::json;
    let id = &job.id;
    let actual = child_rows(db, "SELECT position,attempt,exit_code,signal,signal_name,oom_killed,error,reason,ran_s,started_ms,ended_ms,waited_s FROM ended_job_attempts WHERE job_id=? ORDER BY position", id);
    let expected = job
        .attempts
        .iter()
        .enumerate()
        .map(|(i, end)| {
            let signal = json!(end.signal);
            let tag = signal.as_str().unwrap_or("named").to_ascii_lowercase();
            let reason = [
                "exited",
                "cap",
                "paused",
                "stopped_by_wrq",
                "cancelled",
                "recovered",
            ][i];
            json!([
                i,
                end.attempt,
                end.exit_code,
                tag,
                signal["Named"],
                i64::from(end.oom_killed),
                end.error,
                reason,
                end.ran_s,
                end.started_at.map(wrq_core::UnixMillis::as_millis),
                end.ended_at.map(wrq_core::UnixMillis::as_millis),
                end.waited_s
            ])
        })
        .collect::<Vec<_>>();
    assert_eq!(actual, expected, "{id}: attempts");
    let actual = child_rows(db, "SELECT position,worktree,name,submitted_ms,project,agent,branch,repository,owner FROM ended_job_references WHERE job_id=? ORDER BY position", id);
    let expected = job
        .references
        .iter()
        .enumerate()
        .map(|(i, r)| {
            json!([
                i,
                r.source.worktree,
                r.name,
                r.submitted_ms,
                r.source.project,
                r.source.agent,
                r.source.branch,
                r.source.repository,
                r.source.owner
            ])
        })
        .collect::<Vec<_>>();
    assert_eq!(actual, expected, "{id}: references");
    let actual = child_rows(
        db,
        "SELECT position,cpu_id FROM ended_job_cpu_ids WHERE job_id=? ORDER BY position",
        id,
    );
    assert_eq!(
        actual,
        job.cpu_ids
            .iter()
            .enumerate()
            .map(|(i, cpu)| json!([i, cpu]))
            .collect::<Vec<_>>(),
        "{id}: cpu ids"
    );
    let actual = child_rows(db, "SELECT kind,position,timestamp_ms,cpu_millis FROM ended_job_cpu_series WHERE job_id=? ORDER BY kind,position", id);
    let mut expected = Vec::new();
    if let Some(a) = &job.attempt {
        expected.extend(
            a.series
                .iter()
                .enumerate()
                .map(|(i, s)| json!(["detail", i, s.timestamp_ms, s.cpu_millis])),
        );
        expected.extend(
            a.cpu_history
                .points
                .iter()
                .enumerate()
                .map(|(i, (ms, cpu))| json!(["history", i, ms, cpu])),
        );
    }
    assert_eq!(actual, expected, "{id}: cpu series");
    let actual = child_rows(db, "SELECT kind,position,value FROM ended_job_text_items WHERE job_id=? ORDER BY kind,position", id);
    let mut expected = Vec::new();
    for (kind, items) in [
        (
            "diagnostic",
            job.attempt.as_ref().map_or(&[][..], |a| &a.diagnostics),
        ),
        ("platform", job.platforms.as_deref().unwrap_or_default()),
        ("privileged_service", &job.privileged_services),
    ] {
        expected.extend(items.iter().enumerate().map(|(i, s)| json!([kind, i, s])));
    }
    assert_eq!(actual, expected, "{id}: text items");
    let actual = child_rows(db, "SELECT position,from_ms,to_ms,memory FROM ended_job_waits WHERE job_id=? ORDER BY position", id);
    assert_eq!(
        actual,
        job.meter
            .waits
            .iter()
            .enumerate()
            .map(|(i, w)| json!([i, w.from_ms, w.to_ms, i64::from(w.memory)]))
            .collect::<Vec<_>>(),
        "{id}: waits"
    );
}
