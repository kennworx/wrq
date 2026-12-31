use crate::{waiting_sentence, FirstEnd, QueueHold, WaitingNumbers};

fn numbers() -> WaitingNumbers {
    WaitingNumbers {
        pool_alternative_mib: None,
        needs_cpus: 8,
        cpu_side: crate::Side::General,
        free_tla: 0,
        total_tla: 12,
        free_general: 0,
        total_general: 16,
        lent_tla: 12,
        lending_cap: 12,
        lent_holders: 0,
        needs_memory_mib: 8192,
        free_memory_mib: 6349,
        total_memory_mib: 122_880,
        cpu_holders: 4,
        memory_holders: 4,
        first_end: Some(FirstEnd {
            cap_secs: 1080,
            elapsed_secs: 890,
            in_secs: Some(190),
        }),
        position: 1,
        total_waiting: 12,
        higher_priority: 0,
        hold: None,
        estimate: None,
        counted_cpus: None,
        counted_memory: None,
        brake_reason: None,
        pool_declared_cpus: None,
        pool_overbooked_cpus: None,
        settle_secs: None,
        load_reason: None,
        load_reason_has_room: false,
        pool_state: None,
        waits_for_cpus: true,
        waits_for_memory: false,
    }
}

// r[verify sched.pool-wait]
#[test]
fn two_pool_wait_keeps_both_blockers_when_tests_pool_is_settling() {
    let mut n = numbers();
    n.pool_state = Some("tests pool 20.0%, lent pool 75.0%".into());
    n.settle_secs = Some(12);
    let both = "tests pool: settling (12 s); lent pool: pool load 75.0%";
    n.load_reason = Some(both.into());
    assert!(waiting_sentence(&n).ends_with(both));
}

// r[verify sched.pool-wait]
#[test]
fn room_provenance_follows_the_reason_selected_for_display() {
    let mut n = numbers();
    let accounting = "tests pool: actual room 3.0 of 16";
    n.load_reason = Some(accounting.into());
    n.load_reason_has_room = true;
    assert!(n.sentence_has_room());
    assert!(waiting_sentence(&n).ends_with(accounting));

    n.brake_reason = Some("admission brake holding".into());
    assert!(!n.sentence_has_room());
    assert!(waiting_sentence(&n).ends_with("admission brake holding"));

    n.pool_state = Some("tests pool 0.1%, lent pool 30.0%".into());
    assert!(n.sentence_has_room());
    assert!(waiting_sentence(&n).ends_with(accounting));

    n.hold = Some(QueueHold {
        since: crate::UnixMillis::from_millis(0),
        reason: format!("quoting {accounting}"),
    });
    assert!(!n.sentence_has_room());
    assert!(waiting_sentence(&n).starts_with("queue held since"));
}

#[test]
fn waiting_numbers_publishes_estimate_and_first_release() {
    let mut n = numbers();
    n.estimate = Some(crate::WaitingEstimate {
        result: crate::StartEstimate::Available {
            in_secs: 380,
            source: "gate".into(),
            typical_secs: 580,
            samples: 20,
            overdue_secs: 0,
        },
        interchangeable_cpus: true,
        ignores_lending: true,
        ignores_shares: true,
        first_position_only: true,
    });
    assert!(waiting_sentence(&n).contains(
        "expected start in about 6m20s (estimate from the last 20 runs of gate: median 9m40s)"
    ));
}

#[test]
fn waiting_sentence_renders_unavailable_reasons_without_fabricating_times() {
    for reason in [
        "queue held",
        "job held",
        "disk space",
        "expected start unavailable for shared CPU pools",
        "holder timing unavailable",
        "no cap and fewer than three durations",
        "no holder will free enough",
    ] {
        let mut n = numbers();
        n.first_end = None;
        n.estimate = Some(crate::WaitingEstimate {
            result: crate::StartEstimate::Unavailable {
                reason: reason.into(),
            },
            interchangeable_cpus: true,
            ignores_lending: true,
            ignores_shares: true,
            first_position_only: true,
        });
        assert_eq!(waiting_sentence(&n), format!("#1 of 12, behind 0 jobs of higher priority; needs 8 CPUs; 0 free of 16 general; 12 of 12 TLA CPUs lent; 16 general CPUs held by 4 jobs; — {reason}"));
    }
}

#[test]
fn typical_wait_holder_duration_uses_recent_twenty_or_cap() {
    assert_eq!(
        crate::typical_wait_holder_duration(&[], None),
        Err("— no cap and fewer than three durations")
    );
    assert_eq!(crate::typical_wait_holder_duration(&[], Some(100)), Ok(100));
    let samples: Vec<u64> = (1..=21).collect();
    assert_eq!(
        crate::typical_wait_holder_duration(&samples, Some(100)),
        Ok(11)
    );
    assert_eq!(
        crate::typical_wait_holder_duration(&[20, 10], Some(100)),
        Ok(100)
    );
    assert_eq!(
        crate::typical_wait_holder_duration(&[20, 10, 30], None),
        Ok(20)
    );
}

#[test]
fn typical_wait_holder_duration_rounds_down_without_overflow_at_max_seconds() {
    let samples = [1, u64::MAX, u64::MAX, u64::MAX - 1];
    assert_eq!(
        crate::typical_wait_holder_duration(&samples, None),
        Ok(u64::MAX - 1)
    );
}

#[test]
fn waiting_numbers_tla_sentence() {
    let mut n = numbers();
    n.cpu_side = crate::Side::Tla;
    n.free_tla = 0;
    n.total_tla = 12;
    assert_eq!(waiting_sentence(&n), "#1 of 12, behind 0 jobs of higher priority; needs 8 TLA CPUs; 0 free of 12 TLA; 12 TLA CPUs held by 4 jobs; the first ends in about 3m10s (cap 18m, ran 14m50s)");
}

#[test]
fn waiting_numbers_cpu_sentence() {
    assert_eq!(waiting_sentence(&numbers()), "#1 of 12, behind 0 jobs of higher priority; needs 8 CPUs; 0 free of 16 general; 12 of 12 TLA CPUs lent; 16 general CPUs held by 4 jobs; the first ends in about 3m10s (cap 18m, ran 14m50s)");
}

#[test]
fn waiting_numbers_memory_sentence() {
    let mut n = numbers();
    n.waits_for_cpus = false;
    n.waits_for_memory = true;
    assert_eq!(waiting_sentence(&n), "#1 of 12, behind 0 jobs of higher priority; needs 8.0 GiB; 6.2 GiB free of 120.0 GiB; memory held by 4 jobs; the first ends in about 3m10s (cap 18m, ran 14m50s)");
}

#[test]
fn waiting_numbers_both_sentence() {
    let mut n = numbers();
    n.waits_for_memory = true;
    assert_eq!(waiting_sentence(&n), "#1 of 12, behind 0 jobs of higher priority; needs 8 CPUs; 0 free of 16 general; 12 of 12 TLA CPUs lent; 16 general CPUs held by 4 jobs; needs 8.0 GiB; 6.2 GiB free of 120.0 GiB; memory held by 4 jobs; the first ends in about 3m10s (cap 18m, ran 14m50s)");
}

#[test]
fn waiting_numbers_held_sentence() {
    let mut n = numbers();
    n.hold = Some(QueueHold {
        since: crate::UnixMillis::from_millis(75_104_000),
        reason: "deploy".into(),
    });
    assert_eq!(waiting_sentence(&n), "queue held since 20:51:44 (deploy)");
    n.hold.as_mut().unwrap().reason.clear();
    assert_eq!(waiting_sentence(&n), "queue held since 20:51:44");
}

#[test]
fn waiting_numbers_empty_hands_and_singular() {
    let mut n = numbers();
    n.total_waiting = 1;
    n.cpu_holders = 1;
    n.total_general = 1;
    n.lent_tla = 0;
    n.lending_cap = 0;
    n.first_end = None;
    n.higher_priority = 1;
    n.needs_cpus = 1;
    assert_eq!(waiting_sentence(&n), "#1 of 1, behind 1 job of higher priority; needs 1 CPU; 0 free of 1 general; 0 of 0 TLA CPUs lent; 1 general CPU held by 1 job");
}

#[test]
fn waiting_numbers_elapsed_exceeds_cap() {
    let mut n = numbers();
    n.waits_for_cpus = false;
    n.first_end = Some(FirstEnd {
        cap_secs: 3600,
        elapsed_secs: 3601,
        in_secs: Some(0),
    });
    assert_eq!(
        waiting_sentence(&n),
        "#1 of 12, behind 0 jobs of higher priority; the first ends in about 0s (cap 1h, ran 1h1s)"
    );
}

#[test]
fn counted_cpus_render_measured_against_declared_with_rounding_toward_waiting() {
    let counted = |needs, free, held| crate::WaitingCountedCpus {
        needs_milli_cpus: needs,
        free_milli_cpus: free,
        pool_cpus: 16,
        held_milli_cpus: held,
    };
    let mut n = numbers();
    n.counted_cpus = Some(counted(1850, 1249, 14_751));
    assert!(waiting_sentence(&n).contains(
        "; needs 1.9 CPUs measured (8 declared); 1.2 free of 16 in pool; 12 of 12 TLA CPUs lent; 14.8 counted CPUs held by 4 jobs"
    ));
    n.counted_cpus = Some(counted(8000, 0, 16_000));
    assert!(waiting_sentence(&n).contains("; needs 8 CPUs declared; 0.0 free of 16 in pool; "));
    n.needs_cpus = 1;
    n.counted_cpus = Some(counted(1000, 0, 16_000));
    assert!(waiting_sentence(&n).contains("; needs 1 CPU declared; "));
    n.needs_cpus = 4;
    n.counted_cpus = Some(counted(1000, 0, 16_000));
    assert!(waiting_sentence(&n).contains("; needs 1.0 CPU measured (4 declared); "));
    n.lent_holders = 2;
    n.cpu_holders = 1;
    assert!(waiting_sentence(&n)
        .contains("; 12 of 12 TLA CPUs lent by 2 jobs; 16.0 counted CPUs held by 1 job"));
}
