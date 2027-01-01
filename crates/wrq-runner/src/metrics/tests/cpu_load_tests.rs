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
    for n in 0..=122 {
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
        if [60, 61, 120, 121, 122].contains(&n) {
            let load = history.read(at);
            assert_eq!(load.contains_key(&1), n == 60 || n == 122);
            assert_eq!(load.contains_key(&2), n == 60 || n >= 121);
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
    for n in (0..=184).filter(|n| ![61, 62].contains(n)) {
        let at = start + Duration::from_secs(n);
        let idle = if n < 124 { n } else { n - 1 };
        history.record(at, counters(&format!("cpu0 0 0 0 {idle} 0 0 0 0")));
        assert_eq!(history.window_end(), (n != 0).then_some(at));
        assert_eq!(
            history.read(at).contains_key(&0),
            matches!(n, 60 | 123 | 184)
        );
    }
}

#[test]
fn cpu_load_clips_both_windows_at_fractional_boundaries() {
    let mut history = CpuLoadHistory::default();
    let start = Instant::now();
    let mut busy = 0;
    for n in 0..=30 {
        // Fully busy at 0..2s and one third busy at 50..52s.
        busy += match n {
            1 => 3,
            26 => 1,
            _ => 0,
        };
        let idle = 3 * n - busy;
        history.record(
            start + Duration::from_secs(2 * n),
            counters(&format!("cpu0 {busy} 0 0 {idle} 0 0 0 0")),
        );
    }
    let at = start + Duration::from_millis(61_250);
    history.record(at, counters("cpu0 4 0 0 90 0 0 0 0"));
    let [short, long] = history.read(at)[&0];
    assert!((short - 2.5).abs() < 1e-12);
    assert!((long - 100.0 * (0.75 + 2.0 / 3.0) / 60.0).abs() < 1e-12);
    let stale = at + Duration::from_millis(2500);
    assert_eq!(history.read(stale)[&0], [short, long]);
    assert!(history.read(stale + Duration::from_nanos(1)).is_empty());
}

#[test]
fn cpu_load_keeps_the_last_nanosecond_of_a_spike_then_returns_to_exact_idle() {
    let mut history = CpuLoadHistory::default();
    let start = Instant::now();
    for n in 0..=120 {
        let busy = u64::from(n >= 61);
        let idle = 3 * n - busy;
        let at = start + Duration::from_secs(n);
        history.record(at, counters(&format!("cpu0 {busy} 0 0 {idle} 0 0 0 0")));
        if n == 60 {
            assert_eq!(history.read(at)[&0], [0.0, 0.0]);
        } else if n == 61 {
            let [short, long] = history.read(at)[&0];
            assert!((short - 10.0 / 3.0).abs() < 1e-12);
            assert!((long - 100.0 / 180.0).abs() < 1e-12);
        }
    }
    let end = start + Duration::from_secs(121);
    let almost = end.checked_sub(Duration::from_nanos(1)).unwrap();
    history.record(almost, counters("cpu0 1 0 0 360 0 0 0 0"));
    let [short, long] = history.read(almost)[&0];
    assert_eq!(short.to_bits(), 0);
    assert!(long > 0.0 && long < 1e-9);
    history.record(end, counters("cpu0 1 0 0 361 0 0 0 0"));
    assert_eq!(history.read(end)[&0], [0.0, 0.0]);
}
