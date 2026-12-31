#[test]
fn ls_summary_keeps_display_and_json_fields() {
    let mut running = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    running["attempt"] = serde_json::json!({
        "host": "host", "started_at":wrq_core::UnixMillis::from_millis(1).to_utc_text().unwrap(), "ended_at":null, "memory_limit": 100,
        "usage": {"cpu_millis": 0, "peak_cpu_millis": 0, "memory": 1, "peak_memory": 1, "container_count": 1},
        "last_output_at":"1970-01-01T00:00:00.042Z", "steps": [], "diagnostics": []
    });
    let running: wrq_manager::Job = serde_json::from_value(running).unwrap();
    for job in [running, paused_as("cap")] {
        let summary: wrq_api::types::ClientJobSummary =
            serde_json::from_value(serde_json::to_value(&job).unwrap()).unwrap();
        let json = serde_json::to_value(&summary).unwrap();
        assert_eq!(json["id"], job.id);
        assert_eq!(json["source"]["worktree"], job.source.worktree);
        assert_eq!(json["phase"], format!("{:?}", job.phase));
        if json["phase"] == "Running" {
            assert_eq!(json["attempt"]["last_output_at"], "1970-01-01T00:00:00.042Z");
            assert!(json["attempt"].get("level_series").is_none());
        }
        assert!(json.get("prior_level_series").is_none());
        assert!(json.get("tree").is_none());
        let mut envelope = serde_json::json!({"jobs": [json]});
        crate::http_reads::expand_listing(&mut envelope);
        let decoded: wrq_manager::Job =
            serde_json::from_value(envelope["jobs"][0].clone()).unwrap();
        let mut before = Vec::new();
        let mut after = Vec::new();
        write_jobs(&[job], false, &mut before).unwrap();
        write_jobs(&[decoded], false, &mut after).unwrap();
        assert_eq!(before, after);
    }
}

#[test]
fn status_names_each_pause_by_its_kind_in_the_phase_column() {
    let words: Vec<_> = ["requested", "cap", "interrupted", "resume_failed"]
        .into_iter()
        .map(|kind| {
            let mut out = Vec::new();
            write_jobs(&[paused_as(kind)], false, &mut out).unwrap();
            String::from_utf8(out).unwrap()
        })
        .collect();
    assert_eq!(
        words,
        [
            "abc model Paused test /a Paused(\"at its 300s cap\")\n",
            "abc model AtCap test /a Paused(\"at its 300s cap\")\n",
            "abc model Interrupted test /a Paused(\"at its 300s cap\")\n",
            "abc model ResumeFailed test /a Paused(\"at its 300s cap\")\n",
        ]
    );
}

#[test]
fn only_a_job_with_sidecars_has_a_main_service_to_filter_by() {
    let mut job = job_with("Running", &serde_json::json!(null));
    job.name = "gate".into();
    job.job_file = "[jobs.gate]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n".into();
    assert_eq!(main_service(&job), None);
    job.job_file
        .push_str("[jobs.gate.sidecars.db]\ncpus=1\nmemory='128MiB'\n");
    assert_eq!(main_service(&job).as_deref(), Some("job"));
}

#[test]
fn status_says_pausing_for_a_job_with_a_pause_requested() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["pause_requested"] = serde_json::json!(true);
    let job: wrq_manager::Job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(&[job], false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running pausing test /a written unknown\n"
    );
}

#[test]
fn ls_paused_includes_cap_stops_in_text_but_not_in_json() {
    let jobs: Vec<_> = ["requested", "cap", "interrupted", "resume_failed"]
        .map(paused_as)
        .into();
    let running = job_with("Running", &serde_json::json!(null));
    // A TLA job the memory limit stopped with a kept checkpoint: in the paused phase, with an
    // outcome that is no pause. The page lists it under Paused, so `--paused` must.
    let mut oom = serde_json::to_value(job_with("Paused", &serde_json::json!(null))).unwrap();
    oom["id"] = serde_json::json!("oom");
    oom["outcome"] = serde_json::json!("Oom");
    let oom: wrq_manager::Job = serde_json::from_value(oom).unwrap();
    let all: Vec<_> = jobs.iter().chain([&running, &oom]).cloned().collect();
    let kept = |paused, at_cap, json| {
        let args = crate::cli::LsArgs {
            scope: crate::cli::Scope { all: true, json },
            paused,
            at_cap,
            limit: None,
            before: None,
            all_pages: false,
        };
        all.iter()
            .filter(|job| crate::client::listed(job, &args))
            .map(|job| {
                job.pause_kind()
                    .map_or_else(|| job.id.clone(), |kind| kind.name().to_owned())
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kept(false, false, false).len(),
        6,
        "no flag lists every job"
    );
    assert_eq!(
        kept(true, false, false),
        ["requested", "cap", "interrupted", "resume_failed", "oom"]
    );
    assert_eq!(
        kept(true, false, true),
        ["requested", "interrupted", "resume_failed", "oom"]
    );
    assert_eq!(kept(false, true, false), ["cap"]);
    assert_eq!(kept(true, true, true).len(), 5);
    assert_eq!(running.pause_kind(), None);
}

#[test]
fn ls_next_command_preserves_filters_and_quotes_cursor() {
    let (command, _) = crate::cli::parse([
        "wrq", "ls", "--all", "--json", "--paused", "--at-cap", "--limit", "7",
    ])
    .unwrap();
    let crate::cli::Command::Ls(args) = command else {
        panic!("expected ls")
    };
    assert_eq!(
        crate::client::next_ls_command(&args.scope, &args, "a'b"),
        "wrq ls --all --json --paused --at-cap --limit 7 --before='a'\\''b'"
    );
    let (command, _) = crate::cli::parse(["wrq", "ls"]).unwrap();
    let crate::cli::Command::Ls(args) = command else {
        panic!("expected ls")
    };
    assert_eq!(
        crate::client::next_ls_command(&args.scope, &args, "id"),
        "wrq ls --before id"
    );
}

#[test]
fn ls_parses_the_paused_and_at_cap_filters() {
    let (parsed, context) =
        crate::cli::parse(["wrq", "ls", "--paused", "--at-cap", "--all"]).unwrap();
    assert_eq!(context, None);
    assert_eq!(
        parsed,
        crate::cli::Command::Ls(crate::cli::LsArgs {
            scope: crate::cli::Scope {
                all: true,
                json: false
            },
            paused: true,
            at_cap: true,
            limit: None,
            before: None,
            all_pages: false,
        })
    );
    crate::cli::parse(["wrq", "status", "--paused"]).unwrap_err();
}

#[test]
fn status_and_ls_show_only_the_server_rounding_clause() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["admitted"] = serde_json::json!({"cpus":4, "pool_size":null, "memory_mib":2048, "cap_secs":null, "cpu_rounded_from":3, "cpu_rounding":"asked 3 CPUs, got 4: whole cores"});
    let job: wrq_manager::Job = serde_json::from_value(value.clone()).unwrap();
    for full in [false, true] {
        let mut out = Vec::new();
        crate::client::write_jobs_detail(std::slice::from_ref(&job), false, full, &mut out)
            .unwrap();
        let cpu_note = if full {
            "  CPU: no reading: not sampled yet\n"
        } else {
            ""
        };
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("abc model Running test /a written unknown - asked 3 CPUs, got 4: whole cores\n{cpu_note}")
        );
    }
    value["admitted"]
        .as_object_mut()
        .unwrap()
        .remove("cpu_rounding");
    value["admitted"]
        .as_object_mut()
        .unwrap()
        .remove("cpu_rounded_from");
    let ordinary: wrq_manager::Job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(&[ordinary], false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown\n"
    );
}

#[test]
fn status_shows_the_pool_quota_even_with_a_legacy_pool_mode() {
    for (mode, cpus, label) in [
        ("limit", 8, "limit 8 CPUs"),
        ("limit", 1, "limit 1 CPU"),
        ("shares", 4, "limit 4 CPUs"),
    ] {
        let mut value =
            serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
        value["admitted"] = serde_json::json!({"cpus":cpus, "pool_size":16, "pool_mode":mode, "memory_mib":2048, "cap_secs":null});
        let job: wrq_manager::Job = serde_json::from_value(value).unwrap();
        let mut out = Vec::new();
        write_jobs(&[job], false, &mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("abc model Running test /a written unknown pool {label}\n")
        );
    }
}

#[test]
fn status_shows_lent_allocation_and_last_confirmed_move() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["admitted"] = serde_json::json!({"cpus":4,"pool_size":12,"pool_mode":"limit","pool_lent":true,"memory_mib":2048,"cap_secs":null});
    for (state, label) in [
        ("pending", "pending"),
        ("lent", "confirmed on lent TLA CPUs"),
        ("tests", "confirmed on tests pool CPUs"),
        ("unknown", "unknown"),
    ] {
        value["lent_placement"] = serde_json::json!(state);
        let job: wrq_manager::Job = serde_json::from_value(value.clone()).unwrap();
        let mut out = Vec::new();
        write_jobs_detail(&[job], false, true, &mut out).unwrap();
        assert!(String::from_utf8(out).unwrap().contains(&format!(
            " lent pool limit 4 CPUs reserved · CPU placement: {label}\n"
        )));
    }

    value["admitted"]["pool_lent"] = serde_json::json!(false);
    value["lent_move"] = serde_json::json!({"at_ms":12345,"cpu_ids":[16,17]});
    let job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs_detail(&[job], false, true, &mut out).unwrap();
    assert!(String::from_utf8(out)
        .unwrap()
        .contains(" pool limit 4 CPUs · lent pool moved at 12345 Unix ms to CPUs 16, 17"));
}

#[test]
fn status_shows_the_pool_quota_without_pool_mode() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["admitted"] =
        serde_json::json!({"cpus":4, "pool_size":16, "memory_mib":2048, "cap_secs":null});
    let job: wrq_manager::Job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown pool limit 4 CPUs\n"
    );
    // A job pinned to ids says nothing of a pool; the JSON carries the admission.
    let mut value = serde_json::to_value(&job).unwrap();
    value["admitted"]["pool_size"] = serde_json::json!(null);
    let pinned: wrq_manager::Job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(&[pinned], false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown\n"
    );
    let mut out = Vec::new();
    write_jobs(&[job], true, &mut out).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(json[0]["admitted"]["pool_size"], 16);
}
