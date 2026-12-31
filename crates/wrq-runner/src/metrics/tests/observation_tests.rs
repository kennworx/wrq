use crate::observation::{ContainerView, ObservationThread};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

#[test]
fn local_observation_lists_and_inspects_its_runner() {
    use crate::engine::container_engine::{with_engine, MockEngine};
    let engine = Arc::new(MockEngine::new());
    engine.insert_container(
        "observed-id",
        serde_json::json!({
            "Id": "observed-id",
            "Name": "/observed",
            "State": { "Status": "created", "Running": false, "FinishedAt": "", "ExitCode": 0, "OOMKilled": false, "Error": "", "Pid": 0 },
            "Config": { "Labels": { "wrq.runner": "mine" }, "WorkingDir": "" }
        })
        .to_string(),
        0,
    );
    with_engine(engine, || {
        let containers = crate::observation::local_observation("mine").unwrap();
        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].id(), "observed-id");
    });
}

#[test]
fn the_thread_stops_when_the_handle_is_dropped() {
    struct OnDrop(mpsc::Sender<()>);
    impl Drop for OnDrop {
        fn drop(&mut self) {
            let _ignored = self.0.send(());
        }
    }
    let (ended, end) = mpsc::channel();
    let guard = OnDrop(ended);
    let (started, entered) = mpsc::sync_channel(0);
    let (resume, proceed) = mpsc::sync_channel(0);
    let handle = ObservationThread::spawn(
        move || {
            let _ = &guard;
            started.send(()).unwrap();
            proceed.recv().unwrap();
            Ok(Vec::new())
        },
        || 3000,
        Duration::from_secs(60),
    );
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    drop(handle);
    resume.send(()).unwrap();
    end.recv_timeout(Duration::from_secs(5)).unwrap();
}

#[test]
fn a_failing_listing_keeps_the_previous_snapshot_marked_stale_with_its_age() {
    let (sent, received) = mpsc::sync_channel(0);
    let (resume, proceed) = mpsc::sync_channel(0);
    let time = Arc::new(AtomicU64::new(0));
    let clock = Arc::clone(&time);
    let mut count = 0;
    let handle = ObservationThread::spawn(
        move || {
            count += 1;
            sent.send(()).unwrap();
            proceed.recv().unwrap();
            if count == 1 {
                let container = serde_json::from_str(r#"{"Id":"one","State":{"Running":true,"Status":"running","FinishedAt":"","OOMKilled":false,"ExitCode":0,"Error":""},"Config":{"Labels":{},"WorkingDir":""}}"#).unwrap();
                Ok(vec![ContainerView(container)])
            } else {
                Err("listing failed".into())
            }
        },
        move || clock.load(Ordering::SeqCst),
        Duration::ZERO,
    );
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    time.store(3000, Ordering::SeqCst);
    resume.send(()).unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    let previous = handle.latest();
    assert!(!previous.stale);
    time.store(6000, Ordering::SeqCst);
    resume.send(()).unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    let failed = handle.latest();
    assert!(failed.stale);
    assert_eq!(failed.taken_at, previous.taken_at);
    assert_eq!(failed.containers[0].id(), "one");
    assert_eq!(failed.age(6000), Duration::from_secs(3));
    assert_eq!(failed.age(2999), Duration::ZERO);
    drop(handle);
    let _ignored = resume.send(());
}

#[test]
fn readers_never_block_while_a_listing_is_in_flight() {
    let (started, entered) = mpsc::sync_channel(0);
    let (resume, proceed) = mpsc::sync_channel(0);
    let handle = ObservationThread::spawn(
        move || {
            started.send(()).unwrap();
            proceed.recv().unwrap();
            Ok(Vec::new())
        },
        || 3000,
        Duration::from_secs(1),
    );
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let (sent, received) = mpsc::channel();
    let reader = handle.clone();
    std::thread::spawn(move || sent.send(reader.latest().stale).unwrap());
    assert!(received.recv_timeout(Duration::from_secs(5)).unwrap());
    drop(handle);
    resume.send(()).unwrap();
}

#[test]
fn slow_listings_publish_at_completion_without_an_extra_cadence() {
    let (started, starts) = mpsc::sync_channel(0);
    let (finish, finishes) = mpsc::sync_channel(0);
    let time = Arc::new(AtomicU64::new(0));
    let listing_clock = Arc::clone(&time);
    let clock = Arc::clone(&time);
    let handle = ObservationThread::spawn(
        move || {
            let start = listing_clock.load(Ordering::SeqCst);
            started.send(start).unwrap();
            finishes.recv().unwrap();
            listing_clock.store(start + 30_000, Ordering::SeqCst);
            Ok(Vec::new())
        },
        move || clock.load(Ordering::SeqCst),
        Duration::from_secs(10),
    );
    for start in [0, 30_000, 60_000] {
        // An extra cadence takes ten seconds, beyond the five-second backstop.
        assert_eq!(starts.recv_timeout(Duration::from_secs(5)).unwrap(), start);
        let snapshot = handle.latest();
        if start == 0 {
            assert!(snapshot.stale);
        } else {
            assert!(!snapshot.stale);
            assert_eq!(snapshot.taken_at, start);
        }
        if start < 60_000 {
            finish.send(()).unwrap();
        }
    }
    drop(handle);
    let _ignored = finish.send(());
}

#[test]
fn snapshots_are_published_every_listing() {
    let (sent, received) = mpsc::sync_channel(0);
    let (resume, proceed) = mpsc::sync_channel(0);
    let time = Arc::new(AtomicU64::new(0));
    let clock = Arc::clone(&time);
    let handle = ObservationThread::spawn(
        move || {
            sent.send(()).unwrap();
            proceed.recv().unwrap();
            Ok(Vec::new())
        },
        move || clock.load(Ordering::SeqCst),
        Duration::from_secs(1),
    );
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    time.store(3000, Ordering::SeqCst);
    resume.send(()).unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(handle.latest().taken_at, 3000);
    time.store(6000, Ordering::SeqCst);
    resume.send(()).unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(handle.latest().taken_at, 6000);
    drop(handle);
    let _ignored = resume.send(());
}
