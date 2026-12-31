fn paused_check_fixture(pause: wrq_runner::Pause) -> Fixture {
    Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::manager_tests::tla_submission());
        let id = request.submission.as_ref().unwrap().id.clone();
        coordinator.handle(&request, 0).unwrap();
        coordinator
            .state
            .ledger
            .withdraw(&wrq_core::JobId::new(&id));
        let mut series = crate::progress_tests::shrinking_series();
        series[0].resources.memory_peak = Some(3 << 30);
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.phase = wrq_runner::Phase::Paused;
        job.outcome = Some(wrq_runner::Outcome::Paused(pause));
        job.size = Some(wrq_core::Size::Small);
        job.prior_running_ms = 100_000;
        job.run.started_ms = Some(500);
        job.ended_ms = Some(crate::service::now());
        job.attempt = Some(crate::AttemptStatus {
            timeout_ms: None,
            level_series: series,
            level_sequence: 13,
            facts: None,
            host: "fixture".into(),
            started_ms: 1000,
            ended_ms: Some(61_000),
            memory_limit: 1,
            usage: wrq_runner::ResourceUse {
                peak_memory: 1 << 30,
                ..wrq_runner::ResourceUse::default()
            },
            last_output_at: None,
            steps: vec![],
            diagnostics: vec![],
            series: vec![],
            cpu_history: crate::model::CpuHistory::default(),
            frozen: false,
            overload_freeze: None,
            runner_instance: None,
            pause_requested: false,
            oom_reason: None,
            scratch_dir: None,
            log_lines: None,
        });
    })
}

#[test]
fn a_resumed_paused_check_counts_its_running_time_across_attempts_and_its_level_peak() {
    let cap = wrq_runner::Pause::new(wrq_runner::PauseKind::Cap, "at its 300s cap");
    let fixture = paused_check_fixture(cap);
    let (status, body) = fixture.get("/api/v1/stats?kind=tla");
    assert_eq!(status, 200, "{body}");
    let row = &body["sizes"][0];
    assert_eq!(row["size"], "small");
    assert_eq!(row["outcomes"], json!({"at_cap":1}));
    assert_eq!(row["running_s"]["max"], 160.0);
    assert_eq!(row["peak_max_gib"], 3.0);
    assert_eq!(row["wait_s"], Value::Null);
    assert_eq!(row["cap_s"], 300);
    assert_eq!(body["names"][0]["kind"], "tla");
}

#[test]
fn a_pause_and_a_stop_at_the_cap_are_counted_apart_and_filtered_by_their_own_names() {
    use wrq_runner::{Pause, PauseKind};
    let kinds = [
        (PauseKind::Requested, "paused"),
        (PauseKind::Interrupted, "paused"),
        (PauseKind::ResumeFailed, "paused"),
        (PauseKind::Cap, "at_cap"),
    ];
    for (kind, counted) in kinds {
        let fixture = paused_check_fixture(Pause::new(kind, "t"));
        let get = |query: &str| {
            let (status, body) = fixture.get(query);
            assert_eq!(status, 200, "{body}");
            body
        };
        let body = get("/api/v1/stats?kind=tla");
        assert_eq!(body["sizes"][0]["outcomes"], json!({counted:1}), "{kind:?}");
        // The filter takes the same names: only the other name leaves nothing.
        let other = if counted == "at_cap" {
            "paused"
        } else {
            "at_cap"
        };
        let query = |name| format!("/api/v1/stats?kind=tla&outcome={name}");
        assert_eq!(get(&query(counted))["runs"], 1);
        assert_eq!(get(&query(other))["runs"], 0);
    }
}

#[test]
fn sizes_are_shown_small_to_big_with_containers_last() {
    let mut sizes = ["container", "big", "small", "medium"];
    sizes.sort_by_key(|size| size_rank(size));
    assert_eq!(sizes, ["small", "medium", "big", "container"]);
}

fn hours(count: u64) -> u64 {
    count * 3_600_000
}

#[test]
fn totals_hold_reserved_against_used_memory_and_cpus_in_hours() {
    // Two jobs of two CPUs and 8 GiB, one running an hour and one half an hour.
    let mut first = run("a", "passed", 8.0, 1.0, 3600.0);
    first.used_gib_s = 2.0 * 3600.0;
    first.used_cpu_s = 3600.0;
    let mut second = run("b", "passed", 8.0, 1.0, 1800.0);
    second.used_gib_s = 1.0 * 1800.0;
    second.used_cpu_s = 900.0;
    let total = totals(&[&first, &second], &[], 8, 0, hours(2));
    assert_eq!(total.runs, 2);
    assert!((total.reserved_gib_h - 12.0).abs() < 1e-9);
    assert!((total.used_gib_h - 2.5).abs() < 1e-9);
    assert!((total.unused_share.unwrap() - (1.0 - 2.5 / 12.0)).abs() < 1e-9);
    assert!((total.reserved_cpu_h - 3.0).abs() < 1e-9);
    assert!((total.used_cpu_h - 1.25).abs() < 1e-9);
    // Eight CPUs for two hours, three CPU-hours of them reserved.
    assert!((total.idle_cpu_h - 13.0).abs() < 1e-9);
    assert!((total.hours - 2.0).abs() < 1e-9);
    assert_eq!(total.cpus, 8);
}

#[test]
fn totals_leave_out_jobs_that_were_not_metered_and_have_no_share_of_nothing() {
    let mut old = run("old", "passed", 8.0, 1.0, 3600.0);
    old.metered = false;
    let total = totals(&[&old], &[], 4, 0, hours(1));
    assert_eq!(total.runs, 0);
    assert!(total.reserved_gib_h.abs() < 1e-9);
    assert_eq!(total.unused_share, None);
    // Reserved is more than the host held: nothing was idle, not a negative amount.
    let mut busy = run("busy", "passed", 1.0, 1.0, 36_000.0);
    busy.cpus = 8;
    assert!(totals(&[&busy], &[], 4, 0, hours(1)).idle_cpu_h.abs() < 1e-9);
}

#[test]
fn the_time_bound_is_the_share_of_the_window_with_a_job_waiting_for_memory_or_cpus() {
    let wait = |from: u64, to: u64, memory: bool| Wait {
        from_ms: hours(from),
        to_ms: hours(to),
        memory,
    };
    // Memory waits overlap (1h to 3h and 2h to 4h): their union is three of the ten hours.
    // The CPU wait reaches back before the window began (at hour 5) and counts from there.
    let waits = [
        wait(1, 3, true),
        wait(2, 4, true),
        wait(4, 7, false),
        wait(0, 5, false),
    ];
    let total = totals(&[], &waits, 4, hours(5), hours(15));
    assert!(
        total.memory_bound.abs() < 1e-9,
        "memory waits end before the window"
    );
    assert!(
        (total.cpu_bound - 0.2).abs() < 1e-9,
        "5h to 7h of ten: {}",
        total.cpu_bound
    );
    let all = totals(&[], &waits, 4, 0, hours(10));
    assert!((all.memory_bound - 0.3).abs() < 1e-9);
    assert!((all.cpu_bound - 0.7).abs() < 1e-9);
    // No time observed (even if the clock is behind the start), no share.
    for now in [hours(9), hours(10)] {
        let empty = totals(&[], &waits, 4, hours(10), now);
        assert!(empty.hours.abs() < 1e-9);
        assert!(empty.cpu_bound.abs() < 1e-9);
    }
}

// r[verify api.stats-totals]
#[test]
fn the_stats_answer_carries_the_host_totals_over_every_job_whatever_the_filters() {
    use std::collections::BTreeMap;
    use wrq_runner::Outcome;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let state = &mut coordinator.state;
    let template = state.jobs["job-1"].clone();
    let now = hours(3);
    let first = ended_job(&template, "job-1", "wrq", Outcome::Passed, now - 60_000, 64);
    let second = ended_job(
        &template,
        "job-2",
        "other",
        Outcome::Failed(1),
        now - 60_000,
        128,
    );
    state.jobs.insert(first.id.clone(), first);
    state.jobs.insert(second.id.clone(), second);

    let input = crate::stats::input(state, "fixture", Window::All, now).unwrap();
    let all = crate::stats::stats(&input, &BTreeMap::new(), Window::All);
    let total = &all["totals"];
    assert_eq!(all["runs"], 2);
    assert_eq!(total["runs"], 2);
    let close = |key: &str, expected: f64| {
        let actual = total[key].as_f64().unwrap();
        assert!(
            (actual - expected).abs() < 1e-9,
            "{key}: {actual} vs {expected}"
        );
    };
    close("reserved_gib_h", 0.25 / 60.0);
    close("used_gib_h", (64.0 + 128.0) / 1024.0 / 60.0);
    close("reserved_cpu_h", 2.0 / 60.0);
    assert!(total["unused_share"].as_f64().unwrap() > 0.0);
    assert_eq!(total["memory_bound"], 0.0);

    for (filter, value, rows) in [
        ("project", "other", 1),
        ("kind", "tla", 0),
        ("outcome", "passed", 1),
    ] {
        let query = BTreeMap::from([(filter.into(), value.into())]);
        let filtered = crate::stats::stats(&input, &query, Window::All);
        assert_eq!(filtered["runs"], rows, "{filter}");
        assert_eq!(&filtered["totals"], total, "{filter}");
    }
}

#[test]
fn the_cpus_are_the_hosts_own_or_those_of_every_host_of_the_pool() {
    let home = |config: &wrq_core::HostConfig| {
        config.home(wrq_core::Side::Tla).len() + config.home(wrq_core::Side::General).len()
    };
    drop(Fixture::with_state(|coordinator| {
        let single = home(coordinator.state.ledger.config());
        assert!(single > 0);
        assert_eq!(cpu_count(&coordinator.state), single);
        let pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/arm64"]);
        let both: usize = pool
            .hosts
            .values()
            .map(|host| home(host.ledger.config()))
            .sum();
        assert_eq!(pool.hosts.len(), 2);
        coordinator.state.pool = Some(pool);
        assert_eq!(cpu_count(&coordinator.state), both);
    }));
}
