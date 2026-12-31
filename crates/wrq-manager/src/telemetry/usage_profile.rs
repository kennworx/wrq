//! CPU use by elapsed ten-second step, independent of the sample store.

use crate::sample_store::Sample;
use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
const PROFILE_STEP: Duration = Duration::from_secs(10);
const LOOKAHEAD: Duration = Duration::from_secs(300);

/// An eligible attempt with its known time bounds and CPU ceiling.
#[derive(Clone, Debug)]
pub(crate) struct Attempt {
    pub job: String,
    pub attempt: u64,
    // Keep signed timestamps at the sample store boundary, including pre-epoch values.
    pub start_ms: i64,
    pub end_ms: i64,
    pub declared_cpus: f64,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub(crate) struct Step {
    pub elapsed_s: u64,
    pub cpu: f64,
    pub attempts: usize,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub(crate) struct Position {
    pub elapsed_s: u64,
    pub cpu_now: Option<f64>,
    pub expected_mean: f64,
    pub expected_max: f64,
}

pub(crate) struct Profile {
    pub steps: Option<Vec<Step>>,
    pub attempts_used: usize,
    pub missing: Vec<(String, u64)>,
    pub partial: Vec<(String, u64)>,
    pub reason: Option<String>,
    pub position: Option<Position>,
}

/// Read each attempt once and combine its sampled CPU means by step.
pub(crate) fn build<E>(
    attempts: &[Attempt],
    minimum: usize,
    elapsed_s: Option<u64>,
    mut read: impl FnMut(&Attempt) -> Result<Vec<Sample>, E>,
) -> Result<Profile, E> {
    let mut buckets: BTreeMap<Duration, Vec<f64>> = BTreeMap::new();
    let mut missing = Vec::new();
    let mut partial = Vec::new();
    let mut attempts_used = 0;
    for attempt in attempts {
        let samples = read(attempt)?;
        let valid: Vec<_> = samples
            .iter()
            .filter(|s| s.ts_ms >= attempt.start_ms && s.ts_ms <= attempt.end_ms)
            .collect();
        if valid.is_empty() {
            missing.push((attempt.job.clone(), attempt.attempt));
            continue;
        }
        if valid
            .iter()
            .map(|s| s.ts_ms)
            .min()
            .is_some_and(|first| first > attempt.start_ms)
        {
            partial.push((attempt.job.clone(), attempt.attempt));
        }
        attempts_used += 1;
        for (step, cpu) in sampled_steps(attempt, &valid) {
            buckets
                .entry(step)
                .or_default()
                .push(cpu.min(attempt.declared_cpus));
        }
    }
    let enough = attempts_used >= minimum && !buckets.is_empty();
    let steps = enough.then(|| {
        buckets
            .into_iter()
            .map(|(elapsed, mut cpus)| {
                cpus.sort_by(f64::total_cmp);
                Step {
                    elapsed_s: elapsed.as_secs(),
                    cpu: crate::stats::percentile(&cpus, 50),
                    attempts: cpus.len(),
                }
            })
            .collect::<Vec<_>>()
    });
    let position = elapsed_s
        .map(Duration::from_secs)
        .and_then(|elapsed| steps.as_ref().and_then(|steps| position(steps, elapsed)));
    Ok(Profile {
        steps,
        attempts_used,
        missing,
        partial,
        reason: (!enough).then(|| format!("needs {minimum} earlier runs, has {attempts_used}")),
        position,
    })
}

pub(crate) fn attempt_steps(attempt: &Attempt, samples: &[&Sample]) -> BTreeMap<u64, f64> {
    sampled_steps(attempt, samples)
        .into_iter()
        .map(|(step, cpu)| (step.as_secs(), cpu))
        .collect()
}

fn elapsed_since(time: i64, start: i64) -> Duration {
    Duration::from_millis(u64::try_from(time.saturating_sub(start)).unwrap_or(0))
}

fn step_start(elapsed: Duration, width: Duration) -> Duration {
    let seconds = width.as_secs();
    Duration::from_secs(elapsed.as_secs() / seconds * seconds)
}

fn millis_for_mean(duration: Duration) -> f64 {
    f64::from(u32::try_from(duration.as_millis()).unwrap_or(u32::MAX))
}

fn sampled_steps(attempt: &Attempt, samples: &[&Sample]) -> BTreeMap<Duration, f64> {
    if samples.iter().any(|sample| sample.interval_ms.is_some()) {
        return interval_steps(attempt, samples);
    }
    // Align staggered five-second readings before summing containers. A final reading
    // contributes in its own interval, but not in any following interval.
    let mut intervals = BTreeMap::<Duration, Vec<&Sample>>::new();
    for sample in samples {
        let elapsed = elapsed_since(sample.ts_ms, attempt.start_ms);
        intervals
            .entry(step_start(elapsed, SAMPLE_INTERVAL))
            .or_default()
            .push(sample);
    }
    let mut active = HashMap::<&str, (Duration, f64)>::new();
    let mut buckets = BTreeMap::<Duration, (f64, Duration)>::new();
    for (interval, samples) in intervals {
        active.retain(|_, (last, _)| interval.saturating_sub(*last) <= 2 * SAMPLE_INTERVAL);
        for sample in &samples {
            active.insert(
                sample.container.container_id.as_str(),
                (interval, sample.cpu_usage),
            );
        }
        let bucket = buckets
            .entry(step_start(interval, PROFILE_STEP))
            .or_default();
        bucket.0 +=
            active.values().map(|(_, cpu)| cpu).sum::<f64>() * millis_for_mean(SAMPLE_INTERVAL);
        bucket.1 += SAMPLE_INTERVAL;
        for sample in samples {
            if sample.final_sample {
                active.remove(sample.container.container_id.as_str());
            }
        }
    }
    buckets
        .into_iter()
        .map(|(step, (sum, duration))| (step, sum / millis_for_mean(duration)))
        .collect()
}

fn interval_steps(attempt: &Attempt, samples: &[&Sample]) -> BTreeMap<Duration, f64> {
    let mut buckets = BTreeMap::<Duration, Vec<Sample>>::new();
    for sample in samples {
        let duration = sample
            .interval_ms
            .map_or(SAMPLE_INTERVAL, Duration::from_millis);
        let end = sample.ts_ms.min(attempt.end_ms);
        let mut start = sample
            .ts_ms
            .saturating_sub(i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
            .max(attempt.start_ms);
        while start < end {
            let step = step_start(elapsed_since(start, attempt.start_ms), PROFILE_STEP);
            let next_step = i64::try_from((step + PROFILE_STEP).as_millis()).unwrap_or(i64::MAX);
            let boundary = attempt.start_ms.saturating_add(next_step);
            let part_end = end.min(boundary);
            let mut part = (*sample).clone();
            part.ts_ms = part_end;
            part.interval_ms = Some(u64::try_from(part_end - start).unwrap_or(0));
            buckets.entry(step).or_default().push(part);
            start = part_end;
        }
    }
    buckets
        .into_iter()
        .filter_map(|(step, samples)| {
            let points = crate::run_figures::segments(&samples, i64::MIN, false);
            let (sum, duration) =
                points
                    .into_iter()
                    .fold((0.0, Duration::ZERO), |(sum, total), (cpu, _, millis)| {
                        let duration = Duration::from_millis(millis);
                        (sum + cpu * millis_for_mean(duration), total + duration)
                    });
            (!duration.is_zero()).then(|| (step, sum / millis_for_mean(duration)))
        })
        .collect()
}

fn position(steps: &[Step], elapsed: Duration) -> Option<Position> {
    let last = steps.last()?;
    let current_step = step_start(elapsed, PROFILE_STEP);
    let now = steps
        .iter()
        .find(|s| s.elapsed_s == current_step.as_secs())
        .or_else(|| {
            (elapsed >= Duration::from_secs(last.elapsed_s).saturating_add(PROFILE_STEP))
                .then_some(last)
        });
    let horizon = elapsed.saturating_add(LOOKAHEAD);
    let ahead: Vec<_> = steps
        .iter()
        .filter(|s| s.elapsed_s > current_step.as_secs() && s.elapsed_s <= horizon.as_secs())
        .map(|s| s.cpu)
        .collect();
    let (expected_mean, expected_max) = if ahead.is_empty() {
        let cpu = now?.cpu;
        (cpu, cpu)
    } else {
        (
            ahead.iter().sum::<f64>() / f64::from(u32::try_from(ahead.len()).unwrap_or(u32::MAX)),
            ahead.iter().copied().fold(0.0, f64::max),
        )
    };
    Some(Position {
        elapsed_s: elapsed.as_secs(),
        cpu_now: now.map(|s| s.cpu),
        expected_mean,
        expected_max,
    })
}
