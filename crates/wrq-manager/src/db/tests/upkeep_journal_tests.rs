use super::{publish, Record, Stamp, Timing};
use std::{sync::mpsc, time::Duration};
use wrq_core::UnixMillis;

#[test]
fn upkeep_journal_drops_a_record_when_the_writer_cannot_drain() {
    let (send, pending) = mpsc::sync_channel(1);
    let (finished, result) = mpsc::channel();
    let timing = Timing::steps("runner upkeep");
    let producer = std::thread::spawn(move || {
        publish(&send, Record::Start(timing));
        publish(&send, Record::End(timing, timing.start, 0));
        finished.send(()).unwrap();
    });
    let completed = result.recv_timeout(Duration::from_secs(1));
    assert!(matches!(pending.try_recv(), Ok(Record::Start(_))));
    drop(pending);
    producer.join().unwrap();
    completed.unwrap();
}

#[test]
fn upkeep_journal_preserves_recorded_time_and_lock_hold() {
    let mut timing = Timing::steps("retention tail");
    timing.start.time = UnixMillis::from_millis(10);
    let finish = Stamp {
        time: UnixMillis::from_millis(100),
        at: timing.start.at + Duration::from_millis(90),
    };
    let mut lines = Vec::new();
    Record::Start(timing).write(&mut lines).unwrap();
    Record::Step(timing, finish, "attempt pruning")
        .write(&mut lines)
        .unwrap();
    Record::End(timing, finish, 27).write(&mut lines).unwrap();
    assert_eq!(String::from_utf8(lines).unwrap(), concat!(
        "wrq: upkeep pass=\"retention tail\" event=start ms=10\n",
        "wrq: upkeep pass=\"retention tail\" step=\"attempt pruning\" start_ms=10 end_ms=100 elapsed_ms=90\n",
        "wrq: upkeep pass=\"retention tail\" event=end start_ms=10 end_ms=100 elapsed_ms=90 admission_write_lock_ms=27\n"
    ));
}
