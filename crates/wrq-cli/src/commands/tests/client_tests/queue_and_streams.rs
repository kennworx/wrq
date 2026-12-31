fn running(id: &str, running_s: u64, cap_s: u64) -> wrq_manager::DrainJob {
    wrq_manager::DrainJob {
        id: id.into(),
        name: "gate".into(),
        host: "host".into(),
        running_s,
        cap_s,
        left_s: cap_s.saturating_sub(running_s),
    }
}

#[test]
fn queue_status_prints_the_complete_head_reason_from_http() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let _config = http_config(&format!("http://{}", server.server_addr()));
    let reason = format!(
        "#1 test on host: needs 8; tests pool: actual room 4.3 of 16 {}; lent pool: target 10.2 CPUs - busy 6.9 CPUs - ramp 0.0 CPUs - staged borrowers 0.0 CPUs",
        "long ramp detail ".repeat(30).trim_end(),
    );
    let body = serde_json::to_string(&wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        head_waiting: Some(reason.clone()),
        head_memory_split: Some(wrq_core::MemorySplit {
            memory_mib: 8192,
            tmpfs_mib: 2624,
        }),
        ..Default::default()
    })
    .unwrap();
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), "/api/v1/client/queue-status");
        request
            .respond(wrq_runner::test_http::Response::from_string(body))
            .unwrap();
    });
    let mut out = Vec::new();
    crate::client::execute(
        &crate::cli::Command::Queue {
            command: crate::cli::QueueCommand::Status,
        },
        &mut out,
    )
    .unwrap();
    assert!(String::from_utf8(out).unwrap().ends_with(&format!(
        "{reason}\nqueue head memory: 10816 MiB (8192 MiB + 2624 MiB tmpfs)\n"
    )));
    thread.join().unwrap();
}

#[test]
fn queue_status_says_when_the_hosts_are_idle_and_what_they_wait_for() {
    let hold = wrq_core::QueueHold {
        since: wrq_core::UnixMillis::from_millis(0),
        reason: "deploying".into(),
    };
    let view = wrq_manager::DrainView {
        jobs: vec![running("job-1", 300, 2700), running("job-2", 3300, 3600)],
        idle_in_s: 2400,
    };
    assert_eq!(
        queue_status_text(Some(&hold), &view, UnixMillis::from_millis(190_000)),
        "queue held since 00:00:00 UTC (3m ago): deploying\n\
         2 running; the hosts are idle within 40m00s\n\
         job-1 gate on host: ran 5m00s of 45m00s, 40m00s left\n\
         job-2 gate on host: ran 55m00s of 1h00m, 5m00s left\n"
    );
    let untimed = wrq_manager::DrainView {
        jobs: vec![running("build", 300, 0)],
        idle_in_s: 0,
    };
    let epoch = UnixMillis::from_millis(0);
    assert_eq!(queue_status_text(None, &untimed, epoch), "queue not held\n1 running; no finite idle bound\nbuild gate on host: ran 5m00s, no time cap\n");
    // Past its cap a job is about to be stopped; a free queue says so, and nothing running is safe.
    let late = wrq_manager::DrainView {
        jobs: vec![running("job-3", 90, 60)],
        idle_in_s: 0,
    };
    assert_eq!(
        queue_status_text(None, &late, epoch),
        "queue not held\n1 running; the hosts are idle within 0s\njob-3 gate on host: ran 1m30s of 1m00s, 0s left\n"
    );
    assert_eq!(
        queue_status_text(None, &wrq_manager::DrainView::default(), epoch),
        "queue not held\nnothing is running: a restart loses no job\n"
    );
}

#[test]
fn elastic_targets_text_formats_dry_run_and_cap_reached_lines() {
    let text = crate::client::elastic_targets_text(&[
        wrq_api::types::ElasticGroupTarget {
            group: "gcp-small".into(),
            serving_hosts: 1,
            draining_hosts: 0,
            desired_hosts: 3,
            min_hosts: 0,
            max_hosts: 4,
            unmet_jobs: 5,
            host_hours_used_today: 2.5,
            max_host_hours_per_day: 24,
            spending_cap_reached: false,
            dry_run: true,
            reason: "unmet_demand".into(),
        },
        wrq_api::types::ElasticGroupTarget {
            group: "gcp-cap".into(),
            serving_hosts: 0,
            draining_hosts: 1,
            desired_hosts: 0,
            min_hosts: 0,
            max_hosts: 2,
            unmet_jobs: 1,
            host_hours_used_today: 10.0,
            max_host_hours_per_day: 10,
            spending_cap_reached: true,
            dry_run: false,
            reason: "spending_cap".into(),
        },
    ]);
    assert!(text.contains(
        "elastic gcp-small (dry-run): desired 3 (serving 1, draining 0, bounds 0..=4, unmet 5, 2.5/24h, unmet_demand)\n"
    ));
    assert!(text.contains(
        "elastic gcp-cap (live): desired 0 (serving 0, draining 1, bounds 0..=2, unmet 1, 10.0/10h, cap reached, spending_cap)\n"
    ));
}

fn line(service: &str, stream: Stream, text: &str, newline: bool) -> LogLine {
    LogLine {
        sequence: 0,
        newline,
        timestamp_ms: 0,
        service: service.into(),
        stream,
        text: text.into(),
    }
}

fn sidecar_logs() -> Vec<LogLine> {
    vec![
        line("job", Stream::Stdout, "test a ... ok", true),
        line("db", Stream::Stderr, "LOG:  checkpoint starting", true),
        line("job", Stream::Stderr, "running 1 test", true),
        line("wrq", Stream::Marker, "wrq: note", true),
        line("db", Stream::Stdout, "ready", true),
        line("job", Stream::Stderr, "no newline", false),
    ]
}

fn replayed(main: Option<&str>) -> (String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    replay(sidecar_logs(), main, &mut out, &mut err).unwrap();
    (
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

// r[verify client.output-streams]
#[test]
fn replay_keeps_the_main_services_lines_on_their_own_streams_and_drops_the_sidecars() {
    let (out, err) = replayed(Some("job"));
    assert_eq!(out, "test a ... ok\n");
    assert_eq!(err, "running 1 test\nwrq: note\nno newline\n");
}

// r[verify client.output-streams]
#[test]
fn replay_with_sidecars_prints_every_line_on_its_stream() {
    let (out, err) = replayed(None);
    assert_eq!(out, "test a ... ok\nready\n");
    assert_eq!(
        err,
        "LOG:  checkpoint starting\nrunning 1 test\nwrq: note\nno newline\n"
    );
}
