use super::*;

#[test]
fn replay_rate_counts_all_requests_and_suppressed_empty_waits_per_peer() {
    let mut rates = ReplayRates::default();
    let now = Instant::now();
    let client = Some("192.0.2.1".parse().unwrap());
    let other = Some("192.0.2.2".parse().unwrap());
    let mut line = |peer, at, suppressed, flush| rates.line(peer, at, suppressed, flush, false);
    assert!(line(client, now, true, true).is_none());
    assert!(line(client, now, false, true).is_none());
    assert!(line(client, now + Duration::from_secs(59), true, true).is_none());
    assert!(line(other, now + Duration::from_secs(30), true, true).is_none());
    let later = now + Duration::from_secs(60);
    // At the minute boundary the writer is still busy. Keep both counters until
    // the first subsequent completion that can actually schedule a write.
    assert!(line(client, later, true, false).is_none());
    assert!(line(client, later, false, false).is_none());
    assert_eq!(
        line(client, later, false, true).as_deref(),
        Some("wrq: HTTP replay rate client=Some(192.0.2.1) requests_per_minute=5 suppressed_empty_waits=3")
    );
    assert!(line(client, later, true, true).is_none());
    assert!(line(other, later, false, true).is_none());
    assert_eq!(
        line(other, later + Duration::from_secs(30), false, true).as_deref(),
        Some("wrq: HTTP replay rate client=Some(192.0.2.2) requests_per_minute=2 suppressed_empty_waits=1")
    );
    // New peers cannot grow the diagnostic table without bound.
    for index in 0..1024_u32 {
        assert!(line(Some(IpAddr::V4(index.into())), later, true, true).is_none());
    }
    assert_eq!(rates.peers.len(), 1024);
}

#[test]
fn replay_rollup_counts_slow_reads_omitted_by_busy_writer() {
    let dispatch = Dispatch::default();
    let parked = Parked::default();
    let now = Instant::now();
    let slow = now.checked_sub(Duration::from_secs(1)).unwrap();
    let prior = now.checked_sub(Duration::from_secs(60)).unwrap();
    let writer = crate::replay_listener::hold_diagnostic_slot();
    let peer = "192.0.2.1".parse().unwrap();
    for index in 0..2048_u32 {
        let lines = dispatch.record_direct(IpAddr::V4(index.into()), slow, &parked, false);
        assert_eq!(lines, [None, None]);
    }
    assert_eq!(
        dispatch.record_direct(peer, slow, &parked, false),
        [None, None]
    );
    let make_due = || {
        let mut rates = dispatch.diagnostics.rates.lock().unwrap();
        assert_eq!(rates.peers.len(), 1024);
        rates.peers.get_mut(&Some(peer)).unwrap().0 = prior;
    };
    make_due();
    assert_eq!(
        dispatch.record_direct(peer, slow, &parked, false),
        [None, None]
    );
    // Time spent parked is not slow read work, even when the writer is busy.
    parked.set(Duration::from_secs(10), true);
    assert_eq!(
        dispatch.record_direct(peer, now, &parked, false),
        [None, None]
    );
    drop(writer);
    let [individual, rollup] = dispatch.record_direct(peer, slow, &Parked::default(), true);
    assert!(individual.is_some());
    let rollup = rollup.unwrap();
    assert!(
        rollup.ends_with("private replay listener omitted 2050 slow-read lines"),
        "{rollup}"
    );
    make_due();
    let [_, next] = dispatch.record_direct(peer, now, &parked, true);
    assert!(!next.unwrap().contains("omitted"));
    make_due();
    dispatch
        .diagnostics
        .report(Some(peer), slow, (Duration::ZERO, false));
    make_due();
    dispatch.diagnostics.report_rate(Some(peer), now, false);
}

#[test]
fn full_replay_capacity_refuses_with_503() {
    let dispatch = Dispatch::default();
    let _all_slots = dispatch.reserve_all();
    assert!(dispatch.try_slot().is_none());
    let now = Instant::now();
    let peer: IpAddr = "127.0.0.1".parse().unwrap();
    dispatch.report_refusal(Some(peer));
    assert_eq!(dispatch.peer_counts(peer), Some((1, 0)));
    assert_eq!(dispatch.last_parked(), Some(Duration::ZERO));
    let response = refuse_response(now);
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = wrq_runner::io_runtime()
        .block_on(axum::body::to_bytes(response.into_body(), 4096))
        .unwrap();
    assert_eq!(body.as_ref(), FULL.as_bytes());
}
