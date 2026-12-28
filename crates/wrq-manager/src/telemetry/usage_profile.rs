//! CPU use by elapsed ten-second step, independent of the sample store.

use crate::sample_store::Sample;
use std::collections::{BTreeMap, HashMap};

/// An eligible attempt with its known time bounds and CPU ceiling.
#[derive(Clone, Debug)]
pub(crate) struct Attempt {
    pub job: String,
    pub attempt: u64,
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
    let mut buckets: BTreeMap<u64, Vec<f64>> = BTreeMap::new();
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
        for (step, cpu) in attempt_steps(attempt, &valid) {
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
            .map(|(elapsed_s, mut cpus)| {
                cpus.sort_by(f64::total_cmp);
                Step {
                    elapsed_s,
                    cpu: crate::stats::percentile(&cpus, 50),
                    attempts: cpus.len(),
                }
            })
            .collect::<Vec<_>>()
    });
    let position =
        elapsed_s.and_then(|elapsed| steps.as_ref().and_then(|steps| position(steps, elapsed)));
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
    if samples.iter().any(|sample| sample.interval_ms.is_some()) {
        return interval_steps(attempt, samples);
    }
    // Align staggered five-second readings before summing containers. A final reading
    // contributes in its own interval, but not in any following interval.
    let mut intervals = BTreeMap::<u64, Vec<&Sample>>::new();
    for sample in samples {
        let elapsed = u64::try_from(sample.ts_ms.saturating_sub(attempt.start_ms)).unwrap_or(0);
        // New samples describe the interval ending at this timestamp, rather than an instant.
        let elapsed = if sample.interval_ms.is_some() {
            elapsed.saturating_sub(1)
        } else {
            elapsed
        };
        intervals.entry(elapsed / 5_000).or_default().push(sample);
    }
    let mut active = HashMap::<&str, (u64, f64)>::new();
    let mut buckets = BTreeMap::<u64, (f64, u64)>::new();
    for (interval, samples) in intervals {
        active.retain(|_, (last, _)| interval.saturating_sub(*last) <= 2);
        for sample in &samples {
            active.insert(
                sample.container.container_id.as_str(),
                (interval, sample.cpu_usage),
            );
        }
        let duration = samples
            .iter()
            .map(|sample| sample.interval_ms.unwrap_or(5000))
            .max()
            .unwrap_or(0);
        if duration > 0 {
            let bucket = buckets.entry(interval / 2 * 10).or_default();
            let duration = u32::try_from(duration).unwrap_or(u32::MAX);
            bucket.0 += active.values().map(|(_, cpu)| cpu).sum::<f64>() * f64::from(duration);
            bucket.1 += u64::from(duration);
        }
        for sample in samples {
            if sample.final_sample {
                active.remove(sample.container.container_id.as_str());
            }
        }
    }
    buckets
        .into_iter()
        .map(|(step, (sum, count))| {
            (
                step,
                sum / f64::from(u32::try_from(count).unwrap_or(u32::MAX)),
            )
        })
        .collect()
}

fn interval_steps(attempt: &Attempt, samples: &[&Sample]) -> BTreeMap<u64, f64> {
    let mut buckets = BTreeMap::<u64, Vec<Sample>>::new();
    for sample in samples {
        let duration = i64::try_from(sample.interval_ms.unwrap_or(5000)).unwrap_or(i64::MAX);
        let end = sample.ts_ms.min(attempt.end_ms);
        let mut start = sample.ts_ms.saturating_sub(duration).max(attempt.start_ms);
        while start < end {
            let elapsed = u64::try_from(start.saturating_sub(attempt.start_ms)).unwrap_or(0);
            let step = elapsed / 10_000 * 10;
            let boundary = attempt
                .start_ms
                .saturating_add(i64::try_from((step + 10) * 1000).unwrap_or(i64::MAX));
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
                    .fold((0.0, 0_u64), |(sum, total), (cpu, _, duration)| {
                        (
                            sum + cpu * f64::from(u32::try_from(duration).unwrap_or(u32::MAX)),
                            total + duration,
                        )
                    });
            (duration > 0).then(|| {
                (
                    step,
                    sum / f64::from(u32::try_from(duration).unwrap_or(u32::MAX)),
                )
            })
        })
        .collect()
}

fn position(steps: &[Step], elapsed: u64) -> Option<Position> {
    let last = steps.last()?;
    let current_step = elapsed / 10 * 10;
    let now = steps
        .iter()
        .find(|s| s.elapsed_s == current_step)
        .or_else(|| (elapsed >= last.elapsed_s.saturating_add(10)).then_some(last));
    let ahead: Vec<_> = steps
        .iter()
        .filter(|s| s.elapsed_s > current_step && s.elapsed_s <= elapsed.saturating_add(300))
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
        elapsed_s: elapsed,
        cpu_now: now.map(|s| s.cpu),
        expected_mean,
        expected_max,
    })
}
