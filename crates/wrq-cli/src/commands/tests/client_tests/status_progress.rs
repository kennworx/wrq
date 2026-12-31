#[test]
fn image_hygiene_output_shows_the_sweep_and_warning() {
    let mut report = wrq_core::ImageReport {
        count: 301,
        count_warn: 300,
        wrq_count: 123,
        total_bytes: 456,
        sweep_ms: 789,
        warn: true,
        dangling: Some(100),
        no_progress_passes: Some(3),
        kept: [("not managed by wrq".into(), 178)].into(),
        sweep_error: Some("sweep stopped".into()),
        ..Default::default()
    };
    let render = |report| {
        let mut out = Vec::new();
        crate::client::write_image_reports(&mut out, &[("host".into(), report)].into()).unwrap();
        String::from_utf8(out).unwrap()
    };
    let text = render(report.clone());
    assert!(text.contains("host images: 301 (123 wrq-produced), 456 bytes estimated"));
    assert!(text.contains("last sweep: 789 Unix ms; removed 0; sweep stopped"));
    assert!(text.contains("warning: image count 301 exceeds image_count_warn (300)"));
    assert!(text.contains("kept 178: not managed by wrq"));
    assert!(text.contains("dangling: 100"));
    assert!(text.contains("consecutive over-limit sweeps with no removals: 3"));
    report.count = 299;
    report.warn = false;
    assert!(!render(report).contains("warning"));
}

#[test]
fn image_hygiene_output_propagates_write_failures() {
    struct BrokenAfter(usize);
    impl std::io::Write for BrokenAfter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.0 == 0 {
                Err(std::io::ErrorKind::BrokenPipe.into())
            } else {
                self.0 -= 1;
                Ok(bytes.len())
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let report = wrq_core::ImageReport {
        warn: true,
        sweep_error: Some("sweep stopped".into()),
        kept: [("used by a container".into(), 301)].into(),
        ..Default::default()
    };
    let reports = [("host".into(), report)].into();
    for chunks in 0..100 {
        match crate::client::write_image_reports(&mut BrokenAfter(chunks), &reports) {
            Ok(()) => return,
            Err(error) => assert_eq!(
                error.downcast::<std::io::Error>().unwrap().kind(),
                std::io::ErrorKind::BrokenPipe
            ),
        }
    }
    panic!("expected a complete report within 100 writes");
}

#[test]
fn status_without_a_job_id_lists_the_job_and_its_missing_cpu_reading() {
    let job = job_with("Running", &serde_json::Value::Null);
    let mut out = Vec::new();
    write_jobs_detail(&[job], false, true, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown\n  CPU: no reading: not sampled yet\n"
    );
}

#[test]
fn status_and_ls_show_host_state_and_lost_contact_grace() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["host"] = serde_json::json!("host");
    value["host_state"] = serde_json::json!("silent");
    value["contact"] = serde_json::json!({"LostContact":{"since":"1970-01-01T00:00:01.000Z"}});
    value["grace_left_secs"] = serde_json::json!(42);
    let job: wrq_manager::Job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown host=host (silent) lost contact (42s left)\n"
    );
    let mut out = Vec::new();
    write_jobs(&[job], true, &mut out).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(json[0]["host_state"], "silent");
    assert_eq!(json[0]["grace_left_secs"], 42);
}

fn eta_progress() -> serde_json::Value {
    serde_json::json!({"position":null, "waiting_for":null, "tla":{
        "depth":30, "generated":50_000_000_u64, "distinct":12_400_000_u64, "queue":900_000,
        "estimate":{"state":"eta", "eta_ms":540_000, "confidence":"firm"}}})
}

#[test]
fn status_shows_distinct_states_and_eta() {
    let job = job_with("Running", &eta_progress());
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown - 12.4M distinct states, eta 9m\n"
    );
}

fn compared_progress(comparison: &serde_json::Value) -> serde_json::Value {
    let mut progress = eta_progress();
    progress["comparison"] = comparison.clone();
    progress
}

#[test]
fn status_shows_the_level_against_the_previous_run_and_the_estimate_from_earlier_runs() {
    let comparison = serde_json::json!({
        "depth":41, "running_ms":552_000,
        "previous":{"running_ms":425_000, "difference_ms":127_000, "percent":30, "coarse":false},
        "estimate":{"state":"eta", "runs":4, "eta_ms":{"mid":2_280_000, "half":360_000},
                    "peak_memory":null, "peak_disk":null, "coarse":false}});
    let job = job_with("Running", &compared_progress(&comparison));
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown - 12.4M distinct states, level 41, 9m12s \
         (prev 7m05s, +30%), est 38m ±6m from 4 runs\n"
    );
    // `--json` carries the full comparison.
    let mut out = Vec::new();
    write_jobs(&[job], true, &mut out).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(json[0]["progress"]["comparison"], comparison);
}

#[test]
fn status_without_a_comparable_run_says_there_is_no_estimate() {
    let comparison = serde_json::json!({
        "depth":41, "running_ms":552_000, "previous":null,
        "estimate":{"state":"withheld", "reason":"no_comparable_run"}});
    let job = job_with("Running", &compared_progress(&comparison));
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown - 12.4M distinct states, \
         no estimate: no comparable complete run to estimate from\n"
    );
}

#[test]
fn status_shows_a_queued_jobs_position_and_what_it_waits_for() {
    let job = job_with(
        "Queued",
        &serde_json::json!({"position":2, "waiting_for":"CPUs", "tla":null}),
    );
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Queued test /a - position 2, waiting for CPUs\n"
    );
}

#[test]
fn json_carries_the_progress_numbers() {
    let job = job_with("Running", &eta_progress());
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), true, &mut out).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(json[0]["progress"], eta_progress());
}

#[test]
fn status_and_ls_show_a_frozen_and_a_held_job() {
    let mut frozen = job_with("Running", &serde_json::json!(null));
    frozen.frozen = true;
    let mut held = job_with("Queued", &serde_json::json!(null));
    held.held = Some("nightly build".into());
    let mut unexplained = job_with("Queued", &serde_json::json!(null));
    unexplained.held = Some(String::new());
    let mut out = Vec::new();
    write_jobs(&[frozen.clone(), held, unexplained], false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running frozen test /a written unknown\nabc model Queued held (nightly build) test /a\nabc model Queued held test /a\n"
    );
    let mut json = Vec::new();
    write_jobs(&[frozen], true, &mut json).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(json[0]["frozen"], true);
    assert_eq!(json[0]["held"], serde_json::Value::Null);
}

#[test]
fn json_carries_the_disk_the_history_uses() {
    let mut progress = eta_progress();
    progress["history"] =
        serde_json::json!({"runs":3, "series":2, "used_bytes":4096, "cap_bytes":1_073_741_824_u64});
    let job = job_with("Running", &progress);
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), true, &mut out).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(json[0]["progress"], progress);
}

#[test]
fn status_says_in_words_that_the_host_capped_the_jobs_memory() {
    let job = job_with(
        "Running",
        &serde_json::json!({"memory_cap":{"declared_mib":22528, "cap_mib":8192}}),
    );
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown - declared 22 GiB, capped to 8 GiB\n"
    );
}

#[test]
fn overload_freeze_failure_explanation_notes_a_recent_unfreeze() {
    let mut job = job_with("Ended", &serde_json::json!(null));
    job.attempt = Some(
        serde_json::from_value(serde_json::json!({
            "host":"h", "started_at":wrq_core::UnixMillis::from_millis(1).to_utc_text().unwrap(), "ended_at":wrq_core::UnixMillis::from_millis(61000).to_utc_text().unwrap(), "memory_limit":1024,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_at":null, "steps":[], "diagnostics":[],
            "overload_freeze":{"since":null,"total":"400ms","last_unfreeze_at":"1970-01-01T00:00:01.000Z"}
        }))
        .unwrap(),
    );
    let outcome = wrq_runner::Outcome::Failed(1);
    job.ended_ms = Some(61_000);
    assert_eq!(
        crate::client::job_explanation(&job, &outcome),
        "failed (exit 1); within a minute of an overload unfreeze"
    );
    job.ended_ms = Some(61_001);
    assert_eq!(
        crate::client::job_explanation(&job, &outcome),
        "failed (exit 1)"
    );
}

#[test]
fn a_job_killed_for_memory_names_the_cap_that_lowered_its_limit() {
    let capped = job_with(
        "Ended",
        &serde_json::json!({"memory_cap":{"declared_mib":22528, "cap_mib":8192}}),
    );
    assert_eq!(
        crate::client::job_explanation(&capped, &wrq_runner::Outcome::Oom),
        "oom: killed at its memory limit; capped from 22 GiB by the host's container cap of 8 GiB"
    );
    let plain = job_with("Ended", &serde_json::json!(null));
    assert_eq!(
        crate::client::job_explanation(&plain, &wrq_runner::Outcome::Oom),
        "oom: killed at its memory limit; resubmit with a higher limit"
    );
}

#[test]
fn a_job_whose_containers_passed_the_quota_together_says_so_and_names_the_largest() {
    let mut job = job_with("Ended", &serde_json::json!(null));
    job.attempt = Some(
        serde_json::from_value(serde_json::json!({
            "host":"h", "started_at":wrq_core::UnixMillis::from_millis(1).to_utc_text().unwrap(), "ended_at":wrq_core::UnixMillis::from_millis(2).to_utc_text().unwrap(), "memory_limit":1024,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_at":null, "steps":[], "diagnostics":[],
            "oom_reason":"the job passed its memory quota of 8 GiB (largest: `db`, 5 GiB)"
        }))
        .unwrap(),
    );
    assert_eq!(
        crate::client::job_explanation(&job, &wrq_runner::Outcome::Oom),
        "oom: the job passed its memory quota of 8 GiB (largest: `db`, 5 GiB)"
    );
}

#[test]
fn a_quota_reason_keeps_the_note_of_the_host_cap_that_lowered_the_quota() {
    let mut job = job_with(
        "Ended",
        &serde_json::json!({"memory_cap":{"declared_mib":22528, "cap_mib":8192}}),
    );
    job.attempt = Some(
        serde_json::from_value(serde_json::json!({
            "host":"h", "started_at":wrq_core::UnixMillis::from_millis(1).to_utc_text().unwrap(), "ended_at":wrq_core::UnixMillis::from_millis(2).to_utc_text().unwrap(), "memory_limit":1024,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_at":null, "steps":[], "diagnostics":[],
            "oom_reason":"the job passed its memory quota of 8 GiB (largest: `db`, 5 GiB)"
        }))
        .unwrap(),
    );
    assert_eq!(
        crate::client::job_explanation(&job, &wrq_runner::Outcome::Oom),
        "oom: the job passed its memory quota of 8 GiB (largest: `db`, 5 GiB); \
         capped from 22 GiB by the host's container cap of 8 GiB"
    );
}

#[test]
fn kernel_oom_readings_keep_container_and_checkpoint_resume_advice() {
    let reason =
        "kernel OOM; last sampled container memory: `db` (anon 1 MiB, file 2 MiB, current 3 MiB)";
    let attempt = serde_json::from_value(serde_json::json!({
        "host":"h", "started_at":wrq_core::UnixMillis::from_millis(1).to_utc_text().unwrap(), "ended_at":wrq_core::UnixMillis::from_millis(2).to_utc_text().unwrap(), "memory_limit":1024,
        "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
        "last_output_at":null, "steps":[], "diagnostics":[], "oom_reason":reason
    }))
    .unwrap();
    let mut container = job_with("Ended", &serde_json::json!(null));
    container.attempt = Some(attempt);
    let mut tla = checkpointed("tlc");
    tla.attempt = container.attempt.clone();
    let text = crate::client::job_explanation(&container, &wrq_runner::Outcome::Oom);
    assert!(text.contains("resubmit with a higher limit"), "{text}");
    assert!(text.contains(reason), "{text}");
    let text = crate::client::job_explanation(&tla, &wrq_runner::Outcome::Oom);
    assert!(
        text.contains("resume with wrq tla resume abc --memory <higher>"),
        "{text}"
    );
    assert!(text.contains(reason), "{text}");
}

#[test]
fn recovering_is_said_in_words_and_counts_the_jobs() {
    assert_eq!(
        recovering_note(0, None),
        "wrq: recovering: checking 0 running jobs against Docker; the list is the ledger's and may change"
    );
    assert!(recovering_note(1, None).contains("checking 1 running job against"));
    assert!(recovering_note(3, Some(2))
        .contains("checking 3 running jobs against Docker (2 of 3 checked)"));
}

#[test]
fn a_held_queue_is_said_with_its_time_its_age_and_its_reason() {
    let hold = |reason: &str| wrq_core::QueueHold {
        since: wrq_core::UnixMillis::from_millis((14 * 3600 + 2 * 60 + 11) * 1000),
        reason: reason.into(),
    };
    let at = |seconds_later: u64| {
        UnixMillis::from_millis((14 * 3600 + 2 * 60 + 11 + seconds_later) * 1000)
    };
    assert_eq!(
        queue_hold_note(&hold("deploying 3f2a9c1"), at(190)),
        "queue held since 14:02:11 UTC (3m ago): deploying 3f2a9c1"
    );
    assert_eq!(
        queue_hold_note(&hold(""), at(7 * 3600 + 120)),
        "queue held since 14:02:11 UTC (7h 2m ago)"
    );
    assert_eq!(
        queue_hold_note(&hold(""), at(9)),
        "queue held since 14:02:11 UTC (9s ago)"
    );
}

#[test]
fn queue_hold_age_counts_displayed_seconds_and_clamps_future_times() {
    let hold = wrq_core::QueueHold { since: wrq_core::UnixMillis::from_millis(999), reason: String::new() };
    assert_eq!(
        queue_hold_note(&hold, UnixMillis::from_millis(1000)),
        "queue held since 00:00:00 UTC (1s ago)"
    );
    let future = wrq_core::QueueHold { since: wrq_core::UnixMillis::from_millis(2_500), ..hold };
    assert_eq!(
        queue_hold_note(&future, UnixMillis::from_millis(1000)),
        "queue held since 00:00:02 UTC (0s ago)"
    );
}
