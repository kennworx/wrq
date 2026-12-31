use crate::sample_store::{ContainerId, Sample};
use crate::usage_profile::{attempt_steps, build, Attempt, Position};

fn sample(ts_ms: i64, cpu: f64) -> Sample {
    Sample {
        container: ContainerId {
            container_id: "main".into(),
            job_id: "job".into(),
        },
        ts_ms,
        cpu_usage: cpu,
        memory_usage: 0,
        job_name: None,
        source_project: None,
        kind: None,
        host: None,
        pool: None,
        service: None,
        cpu_throttled_usec: None,
        cpu_pressure_usec: None,
        host_cpu_pressure: Vec::new(),
        memory_peak: None,
        final_cpu_usec: None,
        final_sample: false,
        interval_ms: None,
        reading_count: None,
        cpu_max: None,
        memory_max: None,
    }
}

#[test]
fn sample_straddling_bucket_boundary_contributes_to_both() {
    let attempt = attempt("job", 30_000);
    let mut reading = sample(12_000, 3.0);
    reading.interval_ms = Some(10_000);
    let profile = build(&[attempt], 1, None, |_| -> Result<Vec<Sample>, ()> {
        Ok(vec![reading.clone()])
    })
    .unwrap();
    let steps = profile.steps.unwrap();
    assert_eq!(
        steps
            .iter()
            .map(|s| (s.elapsed_s, s.cpu))
            .collect::<Vec<_>>(),
        vec![(0, 3.0), (10, 3.0)]
    );
}

#[test]
fn ten_second_sample_is_attributed_to_the_interval_it_covers() {
    let attempt = attempt("job", 20_000);
    let mut reading = sample(11_000, 3.0);
    reading.interval_ms = Some(10_000);
    let profile = build(&[attempt], 1, None, |_| -> Result<Vec<Sample>, ()> {
        Ok(vec![reading.clone()])
    })
    .unwrap();
    let steps = profile.steps.unwrap();
    assert_eq!((steps[0].elapsed_s, steps[0].cpu), (0, 3.0));
}

#[test]
fn signed_sample_times_are_clipped_and_means_use_millisecond_spans() {
    let attempt = Attempt {
        start_ms: -10_000,
        ..attempt("job", 1_000)
    };
    let mut before_epoch = sample(-3, 1.0);
    before_epoch.interval_ms = Some(12_000); // Clipped to the start, covering 9,997 ms.
    let mut after_epoch = sample(3, 3.0);
    after_epoch.interval_ms = Some(6);
    let steps = attempt_steps(&attempt, &[&before_epoch, &after_epoch]);
    assert_eq!(steps.keys().copied().collect::<Vec<_>>(), [0, 10]);
    assert!((steps[&0] - 1.0006).abs() < f64::EPSILON);
    assert!((steps[&10] - 3.0).abs() < f64::EPSILON);
}

fn attempt(job: &str, end: i64) -> Attempt {
    Attempt {
        job: job.into(),
        attempt: 0,
        start_ms: 1_000,
        end_ms: end,
        declared_cpus: 4.0,
    }
}

#[test]
fn usage_profile_buckets_caps_and_counts_different_lengths() {
    let attempts = [
        attempt("long", 26_000),
        attempt("short", 11_000),
        attempt("missing", 21_000),
    ];
    let result = build(&attempts, 2, None, |a| -> Result<Vec<Sample>, ()> {
        Ok(match a.job.as_str() {
            "long" => vec![
                sample(1_000, 2.0),
                sample(6_000, 4.0),
                sample(11_000, 8.0),
                sample(16_000, 8.0),
                sample(21_000, 1.0),
            ],
            "short" => vec![sample(1_000, 1.0), sample(6_000, 1.0)],
            _ => vec![],
        })
    })
    .unwrap();
    assert_eq!(result.attempts_used, 2);
    assert_eq!(result.missing, vec![("missing".into(), 0)]);
    assert!(result.partial.is_empty());
    let steps = result.steps.unwrap();
    assert_eq!(
        steps
            .iter()
            .map(|s| (s.cpu, s.attempts))
            .collect::<Vec<_>>(),
        vec![(2.0, 2), (4.0, 1), (1.0, 1)]
    );
}

#[test]
fn usage_profile_requires_minimum_and_propagates_read_error() {
    let attempts = [attempt("one", 11_000), attempt("missing", 11_000)];
    let result = build(&attempts, 2, None, |a| -> Result<Vec<Sample>, ()> {
        Ok(if a.job == "one" {
            vec![sample(1_000, 1.0)]
        } else {
            vec![]
        })
    })
    .unwrap();
    assert!(result.steps.is_none());
    assert_eq!(result.attempts_used, 1);
    assert!(result.reason.is_some());
    assert!(build(&attempts, 1, None, |_| -> Result<Vec<Sample>, &str> {
        Err("read failed")
    })
    .is_err());
    let empty = build(&[], 0, Some(0), |_| -> Result<Vec<Sample>, ()> {
        Ok(vec![])
    })
    .unwrap();
    assert!(empty.steps.is_none());
    assert!(empty.position.is_none());
}

#[test]
fn usage_profile_sums_sidecars_and_marks_partial_readings() {
    let attempts = [attempt("one", 16_000)];
    let mut sidecar = sample(6_000, 0.5);
    sidecar.container.container_id = "db".into();
    sidecar.final_sample = true;
    let result = build(&attempts, 1, Some(0), |_| -> Result<Vec<Sample>, ()> {
        Ok(vec![
            sample(0, 9.0),
            sample(6_000, 1.0),
            sidecar.clone(),
            sample(11_000, 2.0),
            sample(21_000, 9.0),
        ])
    })
    .unwrap();
    assert_eq!(result.partial, vec![("one".into(), 0)]);
    assert_eq!(
        result
            .steps
            .unwrap()
            .iter()
            .map(|s| s.cpu)
            .collect::<Vec<_>>(),
        vec![1.5, 2.0]
    );
    assert_eq!(result.position.unwrap().cpu_now, Some(1.5));
}

#[test]
fn usage_profile_running_position_and_lookahead() {
    let attempts = [attempt("one", 41_000)];
    let data = vec![
        sample(1_000, 4.0),
        sample(11_000, 2.0),
        sample(21_000, 1.0),
        sample(31_000, 3.0),
    ];
    let result = build(&attempts, 1, Some(15), |_| -> Result<Vec<Sample>, ()> {
        Ok(data.clone())
    })
    .unwrap();
    assert_eq!(
        result.position,
        Some(Position {
            elapsed_s: 15,
            cpu_now: Some(2.0),
            expected_mean: 2.0,
            expected_max: 3.0
        })
    );
    let result = build(&attempts, 1, Some(100), |_| -> Result<Vec<Sample>, ()> {
        Ok(data.clone())
    })
    .unwrap();
    assert_eq!(
        result.position,
        Some(Position {
            elapsed_s: 100,
            cpu_now: Some(3.0),
            expected_mean: 3.0,
            expected_max: 3.0
        })
    );
}

#[test]
fn usage_profile_staggered_containers_and_final_sample() {
    let attempts = [attempt("one", 21_000)];
    let mut side_a = sample(2_000, 2.0);
    side_a.container.container_id = "db".into();
    let mut side_b = sample(7_000, 2.0);
    side_b.container.container_id = "db".into();
    side_b.final_sample = true;
    let result = build(&attempts, 1, None, |_| -> Result<Vec<Sample>, ()> {
        Ok(vec![
            sample(1_000, 1.0),
            sample(6_000, 1.0),
            side_a.clone(),
            side_b.clone(),
            sample(11_000, 1.0),
            sample(16_000, 1.0),
        ])
    })
    .unwrap();
    assert_eq!(
        result
            .steps
            .unwrap()
            .iter()
            .map(|s| s.cpu)
            .collect::<Vec<_>>(),
        vec![3.0, 1.0]
    );
}

#[test]
fn usage_profile_final_sidecar_ends_inside_step() {
    let attempts = [attempt("one", 11_000)];
    let mut sidecar = sample(1_000, 2.0);
    sidecar.container.container_id = "db".into();
    sidecar.final_sample = true;
    let result = build(&attempts, 1, None, |_| -> Result<Vec<Sample>, ()> {
        Ok(vec![
            sample(1_000, 1.0),
            sidecar.clone(),
            sample(6_000, 1.0),
        ])
    })
    .unwrap();
    assert_eq!(result.steps.unwrap()[0].cpu, 2.0);
}

#[test]
fn usage_profile_position_keeps_missing_steps_unknown() {
    let attempts = [attempt("one", 51_000)];
    let data = [sample(21_000, 2.0), sample(41_000, 4.0)];
    for elapsed in [0, 30] {
        let result = build(
            &attempts,
            1,
            Some(elapsed),
            |_| -> Result<Vec<Sample>, ()> { Ok(data.to_vec()) },
        )
        .unwrap();
        let position = result.position.unwrap();
        assert_eq!(position.cpu_now, None);
        assert_eq!(position.expected_max, 4.0);
    }
}
