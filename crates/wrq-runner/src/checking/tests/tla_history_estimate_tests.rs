use crate::{
    tla_history_estimate::{
        estimate_from_history, EarlierRun, FromRuns, HistoryEstimate, NoHistoryEstimate, Spread,
    },
    Counts, LevelRecord, LevelResources,
};

pub(crate) const TLX: u64 = 10_000;
const TLC: u64 = 60_000;

/// A level record covering `from..=to`, found `running_ms` into the run.
pub(crate) fn level(from: u64, to: u64, running_ms: u64, resolution_ms: u64) -> LevelRecord {
    LevelRecord {
        kind: "level".into(),
        from_depth: from,
        to_depth: to,
        size: 0,
        counts: Counts {
            depth: to,
            ..Counts::default()
        },
        level_baseline: Counts::default(),
        counts_known: true,
        running_ms,
        resolution_ms,
        coarse: resolution_ms > TLX,
        merged: false,
        resumes: 0,
        wall_ms: 0,
        resources: LevelResources::default(),
    }
}

/// Levels 1 to `depth`, one every `step_ms` of running time, tlx resolution.
pub(crate) fn run(depth: u64, step_ms: u64) -> Vec<LevelRecord> {
    (1..=depth)
        .map(|at| level(at, at, at * step_ms, TLX))
        .collect()
}

fn with_use(mut record: LevelRecord, memory: u64, disk: u64) -> LevelRecord {
    record.resources.memory_current = Some(memory);
    record.resources.memory_peak = Some(memory);
    record.resources.disk_bytes = disk;
    record
}

pub(crate) fn earlier(series: &[LevelRecord], running_ms: u64) -> EarlierRun<'_> {
    EarlierRun {
        complete: true,
        comparable: true,
        running_ms,
        series,
    }
}

fn eta(estimate: HistoryEstimate) -> FromRuns {
    let HistoryEstimate::Eta(from) = estimate else {
        panic!("expected an estimate, got {estimate:?}")
    };
    from
}

fn no_estimate() -> HistoryEstimate {
    HistoryEstimate::Withheld {
        reason: NoHistoryEstimate::NoComparableRun,
    }
}

#[test]
fn the_rest_of_an_earlier_run_is_scaled_by_this_runs_pace() {
    // The earlier run took 10 s a level for 25 levels; this run is at level 10 after 150 s,
    // one and a half times as slow as the earlier run's 100 s there.
    let before = run(25, 10_000);
    let now = run(10, 15_000);
    let from = eta(estimate_from_history(&now, &[earlier(&before, 250_000)]));
    // (250 s - 100 s) left at the earlier pace, times 1.5.
    assert_eq!(
        from.eta_ms,
        Spread {
            mid: 225_000,
            half: 0
        }
    );
    assert_eq!(from.runs, 1);
    assert!(!from.coarse);
}

#[test]
fn the_estimate_shows_the_spread_over_the_runs_and_counts_them() {
    let a = run(20, 10_000);
    let b = run(20, 20_000);
    let c = run(20, 30_000);
    // At level 10 after 100 s: as fast as a, twice as fast as b, three times as fast as c.
    let now = run(10, 10_000);
    let runs = [
        earlier(&a, 200_000),
        earlier(&b, 400_000),
        earlier(&c, 600_000),
    ];
    let from = eta(estimate_from_history(&now, &runs));
    // Each run's rest, at this run's pace: 100 s, 100 s and 100 s.
    assert_eq!(
        from.eta_ms,
        Spread {
            mid: 100_000,
            half: 0
        }
    );
    assert_eq!(from.runs, 3);

    // A run that was slower from the start but faster at the end pulls the estimate apart.
    let mut fast_end = run(20, 10_000);
    fast_end[19].running_ms = 120_000;
    let runs = [earlier(&a, 200_000), earlier(&fast_end, 120_000)];
    let from = eta(estimate_from_history(&now, &runs));
    // 100 s from a, 20 s from fast_end: mean 60 s, each 40 s away.
    assert_eq!(
        from.eta_ms,
        Spread {
            mid: 60_000,
            half: 40_000
        }
    );
    assert_eq!(from.runs, 2);
}

#[test]
fn history_eta_truncates_milliseconds_and_clamps_each_run_before_averaging() {
    let now = [level(6, 6, 10, TLX)];
    let previous = [level(6, 6, 3, TLX)];
    assert_eq!(
        eta(estimate_from_history(&now, &[earlier(&previous, 4)]))
            .eta_ms
            .mid,
        3
    );

    let now = [level(6, 6, u64::MAX, TLX)];
    let previous = [level(6, 6, 1, TLX)];
    let runs = [earlier(&previous, u64::MAX), earlier(&previous, 1)];
    assert_eq!(
        eta(estimate_from_history(&now, &runs)).eta_ms,
        Spread {
            mid: u64::MAX / 2,
            half: u64::MAX / 2 + 1,
        }
    );
}

#[test]
fn no_comparable_complete_run_means_no_estimate() {
    let before = run(25, 10_000);
    let now = run(10, 10_000);
    assert_eq!(estimate_from_history(&now, &[]), no_estimate());
    let mut changed_spec = earlier(&before, 250_000);
    changed_spec.comparable = false;
    let mut partial = earlier(&before, 250_000);
    partial.complete = false;
    assert_eq!(
        estimate_from_history(&now, &[changed_spec, partial]),
        no_estimate()
    );
    let both = [changed_spec, partial, earlier(&before, 250_000)];
    assert_eq!(eta(estimate_from_history(&now, &both)).runs, 1);
    assert!(NoHistoryEstimate::NoComparableRun
        .message()
        .starts_with("no estimate"));
}

#[test]
fn a_run_that_never_reached_this_level_is_left_out() {
    let short = run(8, 10_000);
    let long = run(30, 10_000);
    let now = run(12, 10_000);
    assert_eq!(
        estimate_from_history(&now, &[earlier(&short, 80_000)]),
        no_estimate()
    );
    let from = eta(estimate_from_history(
        &now,
        &[earlier(&short, 80_000), earlier(&long, 300_000)],
    ));
    assert_eq!(from.runs, 1);
    assert_eq!(from.eta_ms.mid, 180_000);
}

#[test]
fn too_few_levels_or_no_time_is_withheld() {
    let before = run(25, 10_000);
    let runs = [earlier(&before, 250_000)];
    assert_eq!(
        estimate_from_history(&run(5, 10_000), &runs),
        HistoryEstimate::Withheld {
            reason: NoHistoryEstimate::TooFewLevels
        }
    );
    assert_eq!(
        estimate_from_history(&[], &runs),
        HistoryEstimate::Withheld {
            reason: NoHistoryEstimate::TooFewLevels
        }
    );
    assert_eq!(
        estimate_from_history(&run(10, 0), &runs),
        HistoryEstimate::Withheld {
            reason: NoHistoryEstimate::NoElapsedTime
        }
    );
    // An earlier run that was at the level in no time gives no pace to compare with.
    let instant = run(25, 0);
    assert_eq!(
        estimate_from_history(&run(10, 10_000), &[earlier(&instant, 250_000)]),
        no_estimate()
    );
    for reason in [
        NoHistoryEstimate::TooFewLevels,
        NoHistoryEstimate::NoElapsedTime,
    ] {
        assert!(reason.message().starts_with("no estimate"));
    }
}

#[test]
fn a_record_covering_several_levels_is_a_step_and_marks_the_estimate_coarse() {
    // TLC once a minute: one record covers levels 1 to 6, the next 7 to 12, and so on.
    let tlc: Vec<_> = (0..5)
        .map(|at| level(at * 6 + 1, at * 6 + 6, (at + 1) * 60_000, TLC))
        .collect();
    // This run is at level 8, 80 s in; the earlier run reached level 8 with its second record,
    // at 120 s, and ended at 300 s.
    let now = run(8, 10_000);
    let from = eta(estimate_from_history(&now, &[earlier(&tlc, 300_000)]));
    assert!(from.coarse);
    // 180 s left at the earlier pace, times 80/120.
    assert_eq!(from.eta_ms.mid, 120_000);
    // The other way round: this run is coarse, the earlier one fine.
    let before = run(25, 10_000);
    let now: Vec<_> = (0..2)
        .map(|at| level(at * 6 + 1, at * 6 + 6, (at + 1) * 60_000, TLC))
        .collect();
    let from = eta(estimate_from_history(&now, &[earlier(&before, 250_000)]));
    assert!(from.coarse);
    // Level 12 after 120 s against the earlier run's 120 s: the same pace.
    assert_eq!(from.eta_ms.mid, 130_000);
}

#[test]
fn markers_after_the_last_level_do_not_move_the_level() {
    let before = run(25, 10_000);
    let mut now = run(10, 10_000);
    let mut heartbeat = level(10, 10, 140_000, TLX);
    heartbeat.kind = "heartbeat".into();
    now.push(heartbeat);
    let alone = estimate_from_history(&run(10, 10_000), &[earlier(&before, 250_000)]);
    assert_eq!(
        estimate_from_history(&now, &[earlier(&before, 250_000)]),
        alone
    );
}

#[test]
fn peaks_are_the_larger_of_this_runs_so_far_and_the_earlier_runs_rest() {
    let gib = 1 << 30;
    // Earlier run: memory and disk grow with the level, peaking at level 25.
    let a: Vec<_> = run(25, 10_000)
        .into_iter()
        .map(|r| with_use(r.clone(), r.to_depth * gib, r.to_depth * 2 * gib))
        .collect();
    let b: Vec<_> = run(25, 10_000)
        .into_iter()
        .map(|r| with_use(r.clone(), r.to_depth * 2 * gib, r.to_depth * gib))
        .collect();
    // This run is at level 10 with 12 GiB of memory and 4 GiB of disk so far.
    let mut now: Vec<_> = run(10, 10_000)
        .into_iter()
        .map(|r| with_use(r.clone(), r.to_depth * gib, r.to_depth * gib / 2))
        .collect();
    now[9] = with_use(now[9].clone(), 12 * gib, 4 * gib);
    let from = eta(estimate_from_history(
        &now,
        &[earlier(&a, 250_000), earlier(&b, 250_000)],
    ));
    // Memory peaks at 25 GiB and 50 GiB, disk at 50 GiB and 25 GiB.
    assert_eq!(
        from.peak_memory,
        Some(Spread {
            mid: 37 * gib + gib / 2,
            half: 12 * gib + gib / 2
        })
    );
    assert_eq!(
        from.peak_disk,
        Some(Spread {
            mid: 37 * gib + gib / 2,
            half: 12 * gib + gib / 2
        })
    );

    // An earlier run that peaked before this level does not lower this run's own peak.
    let mut early_peak = a.clone();
    for record in &mut early_peak[10..] {
        record.resources.memory_current = Some(gib);
        record.resources.memory_peak = Some(gib);
    }
    let from = eta(estimate_from_history(
        &now,
        &[earlier(&early_peak, 250_000)],
    ));
    assert_eq!(
        from.peak_memory,
        Some(Spread {
            mid: 12 * gib,
            half: 0
        })
    );
}

#[test]
fn a_series_without_memory_gives_no_memory_peak() {
    let before = run(25, 10_000);
    let from = eta(estimate_from_history(
        &run(10, 10_000),
        &[earlier(&before, 250_000)],
    ));
    assert_eq!(from.peak_memory, None);
    assert_eq!(from.peak_disk, Some(Spread { mid: 0, half: 0 }));
}

#[test]
fn the_estimate_serialises_as_the_json_a_client_reads() {
    let before = run(25, 10_000);
    let estimate = estimate_from_history(&run(10, 15_000), &[earlier(&before, 250_000)]);
    assert_eq!(
        serde_json::to_value(estimate).unwrap(),
        serde_json::json!({
            "state": "eta",
            "runs": 1,
            "eta_ms": { "mid": 225_000, "half": 0 },
            "peak_memory": null,
            "peak_disk": { "mid": 0, "half": 0 },
            "coarse": false,
        })
    );
    assert_eq!(
        serde_json::to_value(no_estimate()).unwrap(),
        serde_json::json!({ "state": "withheld", "reason": "no_comparable_run" })
    );
}
