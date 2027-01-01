use super::{redundant, Arc, Cadence, CpuLoads, Duration, Instant, Reading, Slot, QUIET};

#[test]
fn quiet_stream_halves_reports_and_acks_without_aging_out_between_checks() {
    let start = Instant::now();
    let mut slot = Slot {
        quiet: true,
        ..Slot::default()
    };
    let mut cadence = Cadence::default();
    let mut credit = 0;
    let mut requested = start;
    let mut reports = 0;
    // A regular check just before delivery would see the old window for >5s.
    let mut check = start + Duration::from_millis(1010);
    let mut bound = None;
    for second in 0..60 {
        let end = start + Duration::from_secs(second);
        let sample = Arc::new((CpuLoads::from([(0, [0.2; 2])]), Some(end)));
        let arrival = end + Duration::from_millis(20);
        while check < arrival {
            if let Some(previous) = bound {
                assert!(check.duration_since(previous) < Duration::from_secs(5));
            }
            if let Some(reading) = slot.reading.take() {
                bound = Some(reading.requested.checked_sub(reading.age).unwrap());
            }
            let tick = Duration::from_secs(1);
            check += slot.review_in(check).unwrap_or(tick).min(tick);
        }
        if cadence.report(&sample, credit).is_some() {
            reports += 1;
            credit = slot.receive(
                Reading {
                    loads: sample.0.clone(),
                    age: Duration::from_millis(20),
                    requested,
                },
                arrival,
            );
            requested = arrival;
        }
    }
    // Three steady streams: 90 reports and 90 ACKs/min, previously 120 of each.
    assert_eq!(reports, 30);
}

#[test]
fn sudden_changes_active_credits_and_reconnects_report_immediately() {
    let start = Instant::now();
    let mut cadence = Cadence::default();
    let sample = |n, load| {
        Arc::new((
            CpuLoads::from([(0, [load; 2])]),
            Some(start + Duration::from_secs(n)),
        ))
    };
    assert!(cadence.report(&sample(0, 0.2), QUIET).is_some());
    assert!(cadence.report(&sample(1, 0.2), QUIET).is_none());
    assert!(cadence.report(&sample(2, 0.2), QUIET).is_some());
    assert!(cadence.report(&sample(3, 95.0), QUIET).is_some());
    assert!(cadence.report(&sample(4, 0.2), QUIET).is_some());
    for (n, credit) in [(5, 1), (6, 2), (7, u8::MAX)] {
        assert!(cadence.report(&sample(n, 0.2), credit).is_some());
    }
    assert!(cadence.report(&Arc::default(), QUIET).is_none());
    assert!(cadence.report(&sample(8, 0.2), QUIET).is_some());
    assert!(Cadence::default().report(&sample(9, 0.2), QUIET).is_some());
}

#[test]
fn quiet_deadline_is_one_shot_and_delayed_windows_restore_full_frequency() {
    let mut slot = Slot {
        quiet: true,
        ..Slot::default()
    };
    let requested = Instant::now();
    let reading = |age| Reading {
        loads: CpuLoads::from([(0, [0.2; 2])]),
        age,
        requested,
    };
    let arrival = requested + Duration::from_secs(2);
    assert_eq!(slot.receive(reading(Duration::ZERO), arrival), QUIET);
    let review = requested + Duration::from_millis(4500);
    assert_eq!(
        slot.review_in(review.checked_sub(Duration::from_millis(300)).unwrap()),
        Some(Duration::from_millis(300))
    );
    assert_eq!(slot.review_in(review), None);
    assert_eq!(slot.review_in(review + Duration::from_secs(1)), None);
    assert_ne!(
        slot.receive(reading(Duration::from_secs(1)), arrival),
        QUIET
    );
    assert_eq!(slot.review_in(arrival), None);
    assert_ne!(slot.receive(reading(Duration::ZERO), review), QUIET);
    assert_eq!(slot.review_in(review), None);
    assert_ne!(
        slot.receive(
            Reading {
                loads: CpuLoads::new(),
                ..reading(Duration::ZERO)
            },
            arrival,
        ),
        QUIET
    );
}

#[test]
fn quiet_reports_preserve_cpu_identity_exact_idle_and_window_changes() {
    let end = Instant::now();
    let next = end + Duration::from_secs(1);
    let sample = |cpu, values| CpuLoads::from([(cpu, values)]);
    let last = Arc::new((sample(0, [0.25, 0.1]), Some(end)));
    assert!(redundant(&last, &sample(0, [0.75, 0.2]), next));
    for loads in [
        sample(0, [0.76, 0.1]),
        sample(0, [0.25, 0.7]),
        sample(0, [0.0, 0.0]),
        sample(1, [0.25, 0.1]),
        sample(0, [f64::NAN, 0.1]),
        CpuLoads::new(),
    ] {
        assert!(!redundant(&last, &loads, next));
    }
    let zero = Arc::new((sample(0, [0.0, 0.0]), Some(end)));
    assert!(!redundant(&zero, &last.0, next));
    assert!(redundant(&zero, &zero.0, next));
    assert!(!redundant(&zero, &sample(0, [0.0, f64::EPSILON]), next));
    let low = Arc::new((sample(0, [0.1, 4.9]), Some(end)));
    let busy = Arc::new((sample(0, [0.1, 5.0]), Some(end)));
    assert!(!redundant(&low, &busy.0, next));
    assert!(!redundant(&busy, &low.0, next));
    assert!(!redundant(&busy, &busy.0, next));
    assert!(!redundant(&last, &last.0, end));
    assert!(!redundant(&last, &last.0, end + Duration::from_secs(2)));
}

#[test]
fn low_admission_and_brake_thresholds_require_every_reading() {
    let mut config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true\n").unwrap();
    let mut slot = Slot::default();
    for (resume, admit, quiet) in [(5, 5, true), (4, 5, false), (5, 4, false)] {
        config.admit_by_load.resume_pressure_pct = resume;
        config.admit_by_load.admit_below_load_pct = admit;
        assert!(slot.take(true, &config).is_none());
        assert_eq!(slot.quiet, quiet);
    }
}
