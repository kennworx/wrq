use crate::{
    estimate_tla,
    tla_estimate::{estimate_levels, Confidence, Estimate, Sample, Withheld, MIN_LEVELS},
    Counts, LevelRecord, LevelResources,
};

/// States expanded per second in the synthetic searches.
const RATE: u64 = 100;
/// The depth at which the synthetic search stops widening.
const PEAK: usize = 10;

/// A breadth-first search that doubles its levels up to `PEAK`, then shrinks them to 80% each,
/// sampled when each level is found: the level is queued, everything before it is expanded.
/// Times are the true ones cut down to `resolution_ms`. The second value is the number of states
/// the whole check expands.
fn synthetic(resolution_ms: u64, coarse: bool) -> (Vec<Sample>, u64) {
    let mut sizes = vec![1000_u64];
    while *sizes.last().unwrap() >= 100 {
        let last = *sizes.last().unwrap();
        let depth = sizes.len();
        sizes.push(if depth < PEAK {
            last * 2
        } else {
            last * 8 / 10
        });
    }
    let total: u64 = sizes.iter().sum();
    let mut distinct = 0;
    let samples = sizes
        .iter()
        .enumerate()
        .map(|(at, size)| {
            distinct += size;
            let expanded = distinct - size;
            Sample {
                depth: u64::try_from(at).unwrap() + 1,
                distinct,
                queue: *size,
                running_ms: expanded * 1000 / RATE / resolution_ms * resolution_ms,
                resolution_ms,
                coarse,
            }
        })
        .collect();
    (samples, total)
}

// r[verify jobs.model-estimate]
#[test]
fn estimate_converges_on_a_synthetic_series() {
    let (samples, total) = synthetic(10_000, false);
    let mut checked = 0;
    for end in (PEAK + 6)..samples.len() - 2 {
        let at = samples[end - 1];
        let truth = (total - (at.distinct - at.queue)) * 1000 / RATE;
        let Estimate::Eta { eta_ms, confidence } = estimate_levels(&samples[..end]) else {
            panic!("no estimate at depth {}", at.depth);
        };
        assert_eq!(confidence, Confidence::Firm);
        // Under a dozen resolutions left, the answer is as good as the clock can tell.
        if truth < 120_000 {
            continue;
        }
        let error = eta_ms.abs_diff(truth) * 100 / truth;
        assert!(
            error <= 8,
            "depth {}: estimated {eta_ms} ms against {truth} ms",
            at.depth
        );
        checked += 1;
    }
    assert!(checked >= 10, "{checked}");
}

// r[verify jobs.model-estimate]
#[test]
fn estimate_is_withheld_with_too_few_levels() {
    let (samples, _) = synthetic(10_000, false);
    let few = &samples[..usize::try_from(MIN_LEVELS).unwrap() - 1];
    assert_eq!(
        estimate_levels(few),
        Estimate::Withheld {
            reason: Withheld::TooFewLevels
        }
    );
    assert_eq!(
        estimate_levels(&[]),
        Estimate::Withheld {
            reason: Withheld::TooFewLevels
        }
    );
    // One sample is not a series, however deep it is.
    assert_eq!(
        estimate_levels(&samples[PEAK..=PEAK]),
        Estimate::Withheld {
            reason: Withheld::TooFewLevels
        }
    );
    assert!(matches!(
        estimate_levels(&samples[..PEAK + 8]),
        Estimate::Eta { .. }
    ));
}

#[test]
fn estimate_keeps_the_saturated_millisecond_window_and_wide_product() {
    let sample = |depth, distinct, queue, running_ms| Sample {
        depth,
        distinct,
        queue,
        running_ms,
        resolution_ms: u64::MAX,
        coarse: false,
    };
    let samples = [
        sample(1, 10, 10, 0),
        sample(2, 12, 8, 0),
        sample(6, 14, 3, u64::MAX),
    ];
    // The six-resolution window clamps to u64::MAX ms and reaches the closer sample at equality.
    // The estimate multiplies in u128 before truncating the quotient.
    assert_eq!(
        estimate_levels(&samples),
        Estimate::Eta {
            eta_ms: u64::try_from(u128::from(u64::MAX) * 3 / 5).unwrap(),
            confidence: Confidence::Firm,
        }
    );
}

#[test]
fn estimate_says_so_when_the_queue_keeps_growing() {
    let (samples, _) = synthetic(10_000, false);
    // Up to the peak every level is bigger than the last.
    let estimate = estimate_levels(&samples[..PEAK]);
    assert_eq!(
        estimate,
        Estimate::Withheld {
            reason: Withheld::QueueGrowing
        }
    );
    let Estimate::Withheld { reason } = estimate else {
        panic!("expected a withheld estimate")
    };
    assert!(reason.message().contains("queue is still growing"));
}

// r[verify jobs.model-estimate]
#[test]
fn estimate_marks_tlc_resolution_as_coarse() {
    let (samples, _) = synthetic(60_000, true);
    let Estimate::Eta { confidence, .. } = estimate_levels(&samples[..PEAK + 10]) else {
        panic!("no estimate");
    };
    assert_eq!(confidence, Confidence::Coarse);
}

#[test]
fn estimate_without_elapsed_time_is_withheld() {
    let (mut samples, _) = synthetic(10_000, false);
    samples.truncate(PEAK + 8);
    for sample in &mut samples {
        sample.running_ms = 0;
    }
    assert_eq!(
        estimate_levels(&samples),
        Estimate::Withheld {
            reason: Withheld::NoElapsedTime
        }
    );
    for reason in [
        Withheld::TooFewLevels,
        Withheld::QueueGrowing,
        Withheld::NoElapsedTime,
    ] {
        assert!(reason.message().starts_with("no "));
    }
}

#[test]
fn a_finished_search_has_nothing_left() {
    let (mut samples, _) = synthetic(10_000, false);
    samples.truncate(PEAK + 8);
    let last = samples.last_mut().unwrap();
    last.queue = 0;
    assert_eq!(
        estimate_levels(&samples),
        Estimate::Eta {
            eta_ms: 0,
            confidence: Confidence::Firm
        }
    );
}

fn record(kind: &str, depth: u64, sample: &Sample) -> LevelRecord {
    LevelRecord {
        kind: kind.into(),
        from_depth: depth,
        to_depth: depth,
        size: 0,
        counts: Counts {
            depth,
            generated: sample.distinct,
            distinct: sample.distinct,
            queue: sample.queue,
        },
        level_baseline: Counts::default(),
        counts_known: true,
        running_ms: sample.running_ms,
        resolution_ms: sample.resolution_ms,
        coarse: sample.coarse,
        merged: false,
        resumes: 0,
        wall_ms: 0,
        resources: LevelResources::default(),
    }
}

#[test]
fn the_kind_entry_reads_levels_and_skips_markers_and_repeats() {
    let (samples, _) = synthetic(10_000, false);
    let samples = &samples[..PEAK + 8];
    let mut series = Vec::new();
    for sample in samples {
        series.push(record("level", sample.depth, sample));
        series.push(record("heartbeat", sample.depth, sample));
        series.push(record("level", sample.depth, sample));
    }
    let mut unknown = record("level", 99, samples.last().unwrap());
    unknown.counts_known = false;
    series.push(unknown);
    assert_eq!(estimate_tla(&series), estimate_levels(samples));
    assert!(matches!(estimate_tla(&series), Estimate::Eta { .. }));
    assert_eq!(
        estimate_tla(&[]),
        Estimate::Withheld {
            reason: Withheld::TooFewLevels
        }
    );
}
