use super::{counters, CpuLoadHistory};
use std::time::{Duration, Instant};

#[test]
fn cpu_load_uses_busy_counters_without_counting_guest_twice() {
    let mut history = CpuLoadHistory::default();
    let start = Instant::now();
    for n in 0..=60 {
        let text = format!(
            "cpu 1 2 3 4\ncpu1 {} 0 0 {} {} 0 0 0 {} 0\ncpu4 {} 0 0 0 0 0 0 0\n",
            30 * n,
            60 * n,
            10 * n,
            20 * n,
            100 * n
        );
        history.record(start + Duration::from_secs(n), counters(&text));
    }
    let at = start + Duration::from_secs(60);
    assert_eq!(history.read(at)[&1], [30.0, 30.0]);
    assert_eq!(history.read(at)[&4], [100.0, 100.0]);
    assert!(!history.read(at).contains_key(&0));
    assert!(history.read(at + Duration::from_secs(3)).is_empty());
}

#[test]
fn cpu_load_drops_missing_and_reset_cpus_until_the_windows_are_complete() {
    let mut history = CpuLoadHistory::default();
    let start = Instant::now();
    for n in 0..=121 {
        let count = if n < 61 { n } else { n - 61 };
        let cpu1 = if n == 61 {
            "cpu1 unreadable".into()
        } else {
            format!("cpu1 {n} 0 0 {n} 0 0 0 0")
        };
        let at = start + Duration::from_secs(n);
        history.record(
            at,
            counters(&format!("{cpu1}\ncpu2 {count} 0 0 {} 0 0 0 0\n", 2 * n)),
        );
        if [60, 61, 120, 121].contains(&n) {
            let load = history.read(at);
            assert_eq!(load.contains_key(&1), n == 60);
            assert_eq!(load.contains_key(&2), n == 60 || n == 121);
        }
    }
}

#[test]
fn cpu_load_weights_time_and_clips_the_first_interval() {
    let mut history = CpuLoadHistory::default();
    let start = Instant::now();
    for n in 0..=30 {
        let idle = if n < 26 { 100 * n } else { 2600 };
        let busy = if n < 26 { 0 } else { 100 * (n - 26) };
        history.record(
            start + Duration::from_secs(2 * n),
            counters(&format!("cpu0 {busy} 0 0 {idle} 0 0 0 0")),
        );
    }
    let at = start + Duration::from_secs(61);
    assert_eq!(history.read(at)[&0], [80.0, 100.0 * 8.0 / 60.0]);
}

#[test]
fn cpu_load_rejects_zero_progress_and_missed_reads() {
    let mut history = CpuLoadHistory::default();
    let start = Instant::now();
    for n in (0..=61).filter(|n| ![30, 31].contains(n)) {
        let at = start + Duration::from_secs(n);
        history.record(at, counters("cpu0 0 0 0 0 0 0 0 0"));
        assert!(history.read(at).is_empty());
    }
}
