use crate::{
    tla_history_compare::{compare_with_history, Previous, RunComparison},
    tla_history_estimate::{EarlierRun, FromRuns, HistoryEstimate, NoHistoryEstimate, Spread},
    tla_history_estimate_tests::{earlier, level, run, TLX},
    LevelRecord,
};

/// One level record at `depth`, `running_ms` into a run.
fn at(depth: u64, running_ms: u64) -> Vec<LevelRecord> {
    vec![level(depth, depth, running_ms, TLX)]
}

fn compared(now: &[LevelRecord], runs: &[EarlierRun]) -> RunComparison {
    compare_with_history(now, runs).expect("a level to compare")
}

#[test]
fn a_run_is_compared_with_the_previous_run_at_its_level() {
    // Level 41 after 8m12s against 6m50s: 82 s behind, 20 per cent slower.
    let now = run(41, 12_000);
    let before = run(50, 10_000);
    let comparison = compared(&now, &[earlier(&before, 500_000)]);
    assert_eq!((comparison.depth, comparison.running_ms), (41, 492_000));
    assert_eq!(
        comparison.previous,
        Some(Previous {
            running_ms: 410_000,
            difference_ms: 82_000,
            percent: 20,
            coarse: false,
        })
    );
    // The rest of that run, 90 s, at this run's pace: 90 * 492 / 410.
    let HistoryEstimate::Eta(from) = comparison.estimate else {
        panic!("expected an estimate")
    };
    assert_eq!(
        (from.runs, from.eta_ms),
        (
            1,
            Spread {
                mid: 108_000,
                half: 0
            }
        )
    );
    assert_eq!(
        comparison.render(),
        "level 41, 8m12s (prev 6m50s, +20%), est 2m from 1 run"
    );
}

#[test]
fn a_faster_run_is_behind_by_a_negative_difference() {
    let now = run(41, 9_000);
    let before = run(50, 10_000);
    let comparison = compared(&now, &[earlier(&before, 500_000)]);
    let previous = comparison.previous.expect("a previous run");
    assert_eq!((previous.difference_ms, previous.percent), (-41_000, -10));
    assert!(comparison
        .render()
        .starts_with("level 41, 6m09s (prev 6m50s, -10%), est "));
}

#[test]
fn comparisons_keep_signed_rounding_and_the_legacy_overflow_sentinel() {
    for (running, previous, difference, percent) in [
        (199, 200, -1, -1),
        (201, 200, 1, 1),
        (1, u64::MAX, i64::MAX, -100),
        (u64::MAX, 1, i64::MAX, i64::MAX),
    ] {
        let before = at(6, previous);
        let previous = compared(&at(6, running), &[earlier(&before, previous)])
            .previous
            .unwrap();
        assert_eq!(
            (previous.difference_ms, previous.percent),
            (difference, percent)
        );
    }
}

#[test]
fn the_previous_run_is_the_newest_comparable_complete_one_that_reached_the_level() {
    let now = run(41, 12_000);
    let newest_partial = run(50, 1_000);
    let changed_spec = run(50, 2_000);
    let too_short = run(30, 3_000);
    let wanted = run(50, 10_000);
    let older = run(50, 5_000);
    let mut partial = earlier(&newest_partial, 50_000);
    partial.complete = false;
    let mut changed = earlier(&changed_spec, 100_000);
    changed.comparable = false;
    let runs = [
        partial,
        changed,
        earlier(&too_short, 90_000),
        earlier(&wanted, 500_000),
        earlier(&older, 250_000),
    ];
    let comparison = compared(&now, &runs);
    assert_eq!(
        comparison.previous.map(|previous| previous.running_ms),
        Some(410_000)
    );
    let HistoryEstimate::Eta(from) = comparison.estimate else {
        panic!("expected an estimate")
    };
    assert_eq!(from.runs, 2, "the two runs that count and reached it");
}

#[test]
fn with_no_comparable_complete_run_it_says_so_and_shows_nothing_else() {
    let now = run(41, 12_000);
    let before = run(50, 10_000);
    let mut partial = earlier(&before, 500_000);
    partial.complete = false;
    let mut changed = earlier(&before, 500_000);
    changed.comparable = false;
    for runs in [vec![], vec![partial, changed]] {
        let comparison = compared(&now, &runs);
        assert_eq!(comparison.previous, None);
        assert_eq!(
            comparison.estimate,
            HistoryEstimate::Withheld {
                reason: NoHistoryEstimate::NoComparableRun
            }
        );
        assert_eq!(
            comparison.render(),
            "no estimate: no comparable complete run to estimate from"
        );
    }
}

#[test]
fn a_run_with_no_level_has_nothing_to_compare() {
    let before = run(50, 10_000);
    assert_eq!(
        compare_with_history(&[], &[earlier(&before, 500_000)]),
        None
    );
    let mut heartbeat = level(1, 1, 5_000, TLX);
    heartbeat.kind = "heartbeat".into();
    assert_eq!(
        compare_with_history(&[heartbeat], &[earlier(&before, 500_000)]),
        None
    );
}

#[test]
fn too_few_levels_still_compares_the_time_but_gives_no_estimate() {
    let now = run(4, 12_000);
    let before = run(50, 10_000);
    let comparison = compared(&now, &[earlier(&before, 500_000)]);
    assert_eq!(
        comparison.previous.map(|previous| previous.percent),
        Some(20)
    );
    assert_eq!(
        comparison.render(),
        "level 4, 48s (prev 40s, +20%), no estimate yet: too few levels searched"
    );
}

#[test]
fn the_estimate_shows_its_spread_and_how_many_runs_it_rests_on() {
    // At level 10 after 150 s; both earlier runs were there after 100 s but differ in their rest.
    let now = run(10, 15_000);
    let a = run(20, 10_000);
    let mut fast_end = run(20, 10_000);
    fast_end[19].running_ms = 120_000;
    let comparison = compared(&now, &[earlier(&a, 200_000), earlier(&fast_end, 120_000)]);
    // 100 s from a, 20 s from fast_end, both scaled by 150 / 100.
    assert_eq!(
        comparison.estimate,
        HistoryEstimate::Eta(FromRuns {
            runs: 2,
            eta_ms: Spread {
                mid: 90_000,
                half: 60_000
            },
            peak_memory: None,
            peak_disk: Some(Spread { mid: 0, half: 0 }),
            coarse: false,
        })
    );
    assert!(
        comparison.render().ends_with("est 2m ±1m from 2 runs"),
        "{}",
        comparison.render()
    );
}

#[test]
fn a_coarser_earlier_run_is_marked_and_stays_a_step() {
    // The earlier record covers levels 7 to 12 and is the one the run's level 8 is set against.
    let now = at(8, 90_000);
    let mut before = run(6, 10_000);
    before.push(level(7, 12, 120_000, 60_000));
    before.push(level(13, 13, 130_000, TLX));
    let comparison = compared(&now, &[earlier(&before, 300_000)]);
    let previous = comparison.previous.expect("a previous run");
    assert_eq!((previous.running_ms, previous.coarse), (120_000, true));
    assert_eq!(previous.percent, -25);
    assert!(comparison.render().ends_with("(coarse)"));
}

#[test]
fn the_percentage_rounds_to_the_nearest_whole_number() {
    let before = at(20, 3_000);
    for (now_ms, percent) in [
        (4_000, 33),
        (5_000, 67),
        (3_000, 0),
        (2_000, -33),
        (1_000, -67),
        (3_015, 1),
        (2_985, -1),
    ] {
        let comparison = compared(&at(20, now_ms), &[earlier(&before, 6_000)]);
        assert_eq!(
            comparison.previous.map(|previous| previous.percent),
            Some(percent),
            "{now_ms} ms against 3000 ms"
        );
    }
}

#[test]
fn an_earlier_run_that_reached_the_level_in_no_time_has_no_ratio() {
    let now = run(41, 12_000);
    let instant = at(41, 0);
    let before = run(50, 10_000);
    let comparison = compared(
        &now,
        &[earlier(&instant, 10_000), earlier(&before, 500_000)],
    );
    assert_eq!(
        comparison.previous.map(|previous| previous.running_ms),
        Some(410_000)
    );
}

#[test]
fn times_read_in_the_unit_that_fits() {
    let before = at(20, 1_000);
    for (now_ms, text) in [
        (45_000, "level 20, 45s (prev 1s, +4400%)"),
        (59_999, "level 20, 59s (prev 1s, +5900%)"),
        (552_000, "level 20, 9m12s (prev 1s, +55100%)"),
        (3_900_000, "level 20, 1h05m (prev 1s, +389900%)"),
    ] {
        let comparison = compared(&at(20, now_ms), &[earlier(&before, 6_000)]);
        assert!(
            comparison.render().starts_with(text),
            "{now_ms}: {}",
            comparison.render()
        );
    }
}

#[test]
fn the_comparison_serialises_with_every_number() {
    let now = run(41, 12_000);
    let before = run(50, 10_000);
    let json = serde_json::to_value(compared(&now, &[earlier(&before, 500_000)])).unwrap();
    assert_eq!(json["depth"], 41);
    assert_eq!(json["running_ms"], 492_000);
    assert_eq!(json["previous"]["running_ms"], 410_000);
    assert_eq!(json["previous"]["difference_ms"], 82_000);
    assert_eq!(json["previous"]["percent"], 20);
    assert_eq!(json["estimate"]["state"], "eta");
    assert_eq!(json["estimate"]["runs"], 1);
    let back: RunComparison = serde_json::from_value(json).unwrap();
    assert_eq!(back.previous.map(|previous| previous.percent), Some(20));
}
