use crate::{
    progress_tla, Confidence, Counts, Estimate, LevelRecord, LevelResources, TlaProgress, Withheld,
};

fn record(kind: &str, depth: u64, distinct: u64, queue: u64, running_ms: u64) -> LevelRecord {
    LevelRecord {
        kind: kind.into(),
        from_depth: depth,
        to_depth: depth,
        size: 0,
        counts: Counts {
            depth,
            generated: distinct * 3,
            distinct,
            queue,
        },
        level_baseline: Counts::default(),
        counts_known: true,
        running_ms,
        resolution_ms: 10_000,
        coarse: false,
        merged: false,
        resumes: 0,
        wall_ms: 0,
        resources: LevelResources::default(),
    }
}

fn eta(distinct: u64, eta_ms: u64, confidence: Confidence) -> TlaProgress {
    TlaProgress {
        depth: 30,
        generated: distinct * 3,
        distinct,
        queue: 1000,
        estimate: Estimate::Eta { eta_ms, confidence },
    }
}

#[test]
fn render_names_the_distinct_states_and_the_eta() {
    for (distinct, eta_ms, text) in [
        (12_400_000, 540_000, "12.4M distinct states, eta 9m"),
        (999, 45_000, "999 distinct states, eta 45s"),
        (1_500, 0, "1.5k distinct states, eta 0s"),
        (2_300_000_000, 3_900_000, "2.3B distinct states, eta 1h05m"),
        // A span rounds up, so the eta is never shorter than the estimate.
        (12_400_000, 61_000, "12.4M distinct states, eta 2m"),
    ] {
        assert_eq!(eta(distinct, eta_ms, Confidence::Firm).render(), text);
    }
}

#[test]
fn render_flags_a_coarse_eta() {
    assert_eq!(
        eta(12_400_000, 540_000, Confidence::Coarse).render(),
        "12.4M distinct states, eta 9m (coarse)"
    );
}

#[test]
fn render_says_why_there_is_no_eta() {
    let mut progress = eta(5_000, 0, Confidence::Firm);
    progress.estimate = Estimate::Withheld {
        reason: Withheld::QueueGrowing,
    };
    assert_eq!(
        progress.render(),
        "5.0k distinct states, no honest estimate: the queue is still growing"
    );
}

#[test]
fn progress_reads_the_latest_level_and_ignores_markers() {
    assert_eq!(progress_tla(&[]), None);
    let mut unknown = record("level", 4, 0, 0, 0);
    unknown.counts_known = false;
    assert_eq!(progress_tla(&[unknown.clone()]), None);
    let series = vec![
        record("level", 1, 100, 100, 0),
        record("level", 2, 250, 200, 10_000),
        record("heartbeat", 2, 999_999, 0, 20_000),
        unknown,
    ];
    let progress = progress_tla(&series).unwrap();
    assert_eq!(
        (
            progress.depth,
            progress.generated,
            progress.distinct,
            progress.queue
        ),
        (2, 750, 250, 200)
    );
    assert_eq!(
        progress.estimate,
        Estimate::Withheld {
            reason: Withheld::TooFewLevels
        }
    );
}

#[test]
fn progress_serialises_the_numbers_for_the_page() {
    let json = serde_json::to_value(eta(12_400_000, 540_000, Confidence::Firm)).unwrap();
    assert_eq!(json["distinct"], 12_400_000);
    assert_eq!(json["estimate"]["state"], "eta");
    assert_eq!(json["estimate"]["eta_ms"], 540_000);
    assert_eq!(json["estimate"]["confidence"], "firm");
}
