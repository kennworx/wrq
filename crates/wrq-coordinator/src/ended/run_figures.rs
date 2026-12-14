//! Pure per-attempt resource figures from container samples.
//!
//! Integrate each container's interval over non-overlapping segments. A zero-duration final marker
//! keeps the cumulative counter without counting the interval twice. Live peaks retain the existing
//! timestamp-aligned lookback so admission sees recent bursts.
#![allow(
    dead_code,
    reason = "aggregate queries serve the job API in a later step"
)]
use std::collections::{BTreeMap, HashMap};

use crate::sample_store::{Sample, SampleStore, StoreError};
use serde::{Deserialize, Serialize};

/// A grouping key independent of the submitting branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum FiguresKey {
    /// A container job's project and declared name.
    Container { project: String, job: String },
    /// A CI job's repository, workflow and job name, independent of branch.
    Ci {
        repo_id: u64,
        workflow: String,
        job: String,
    },
    /// The qualified CI key for a forge that does not own the legacy namespace.
    NamedCi {
        forge_name: String,
        repo_id: u64,
        workflow: String,
        job: String,
    },
}

/// One attempt's CPU and memory figures.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RunFigures {
    /// Mean CPU use in cores.
    pub cpu_mean: f64,
    /// Median CPU use in cores.
    pub cpu_median: f64,
    /// 90th percentile CPU use in cores.
    pub cpu_p90: f64,
    /// Largest CPU use in cores.
    pub cpu_peak: f64,
    /// Largest cgroup memory peak, or sampled job memory when none is available, in bytes.
    pub memory_peak: u64,
    /// Sum of each container's largest throttled-time counter in microseconds.
    pub throttled_usec: u64,
    /// Frozen time in microseconds; zero until overload freezing is implemented.
    pub frozen_usec: u64,
    /// Fraction of attempt time with CPU contention, or unknown without pool load or container pressure.
    #[serde(default)]
    pub contended_share: Option<f64>,
    /// Whether `memory_peak` sums the job's containers. Figures kept before that took the largest
    /// container alone, which undercounts a job with a sidecar, so admission does not trust them.
    #[serde(default)]
    pub memory_summed: bool,
}

/// An attempt and its inclusive time range.
pub(crate) struct AttemptWindow {
    pub job: String,
    pub attempt: u64,
    /// Start of this attempt, bounding the alignment lookback.
    pub attempt_start: i64,
    pub from: i64,
    pub to: i64,
}

/// Statistics over aligned sample readings.
#[derive(Serialize)]
pub(crate) struct AggregateFigures {
    pub cpu_mean: f64,
    pub cpu_median: f64,
    pub cpu_p90: f64,
    pub cpu_peak: f64,
    pub memory_mean: f64,
    pub memory_median: f64,
    pub memory_p90: f64,
    pub memory_peak: f64,
}

/// Figures and the attempts with missing or incomplete raw readings in the requested range.
pub(crate) struct AggregateResult {
    pub figures: Option<AggregateFigures>,
    pub missing: Vec<(String, u64)>,
    pub partial: Vec<(String, u64)>,
}

// No early sampling grace is assumed when claiming full raw coverage.
const COVERAGE_START_TOLERANCE_MS: i64 = 0;

/// Summary of eligible recent run figures.
#[derive(Serialize)]
pub(crate) struct LastSummary {
    pub cpu_p90_median: f64,
    pub memory_peak_max: u64,
}

/// Aggregate the raw readings in each attempt's range.
pub(crate) fn aggregate<S: SampleStore>(
    store: &S,
    windows: &[AttemptWindow],
) -> Result<AggregateResult, StoreError> {
    let mut cpus = Vec::new();
    let mut memories = Vec::new();
    let mut weights = Vec::new();
    let mut cpu_peaks = Vec::new();
    let mut memory_peaks = Vec::new();
    let mut missing = Vec::new();
    let mut partial = Vec::new();
    for window in windows {
        let mut samples = Vec::new();
        for id in store.containers(&window.job)? {
            let start = window.from.saturating_sub(10_000).max(window.attempt_start);
            samples.extend(store.read(&id, start, window.to)?);
        }
        if let Some(first) = samples
            .iter()
            .map(|sample| sample.ts_ms)
            .filter(|&time| time >= window.from)
            .min()
        {
            if first > window.from.saturating_add(COVERAGE_START_TOLERANCE_MS) {
                partial.push((window.job.clone(), window.attempt));
            }
            let points = segments(&samples, window.from, false);
            for (cpu, memory, _) in segments(&samples, window.from, true) {
                cpu_peaks.push(cpu);
                memory_peaks.push(memory_as_float(memory));
            }
            for (cpu, memory, weight) in points {
                cpus.push(cpu);
                memories.push(memory_as_float(memory));
                weights.push(weight);
            }
        } else {
            missing.push((window.job.clone(), window.attempt));
        }
    }
    let figures = if cpus.is_empty() {
        None
    } else {
        Some(AggregateFigures {
            cpu_mean: weighted_mean(&cpus, &weights),
            cpu_median: weighted_percentile(&cpus, &weights, 50),
            cpu_p90: weighted_percentile(&cpus, &weights, 90),
            cpu_peak: cpu_peaks.into_iter().reduce(f64::max).unwrap_or(0.0),
            memory_mean: weighted_mean(&memories, &weights),
            memory_median: weighted_percentile(&memories, &weights, 50),
            memory_p90: weighted_percentile(&memories, &weights, 90),
            memory_peak: memory_peaks.into_iter().reduce(f64::max).unwrap_or(0.0),
        })
    };
    Ok(AggregateResult {
        figures,
        missing,
        partial,
    })
}

/// Summarize the newest eligible figures for a grouping key.
pub(crate) fn last_summary<S: SampleStore>(
    store: &S,
    key: &FiguresKey,
    limit: u32,
) -> Result<Option<LastSummary>, StoreError> {
    let figures = store.last_figures(key, limit)?;
    if figures.is_empty() {
        return Ok(None);
    }
    let mut cpus: Vec<_> = figures.iter().map(|f| f.cpu_p90).collect();
    cpus.sort_by(f64::total_cmp);
    Ok(Some(LastSummary {
        cpu_p90_median: crate::stats::percentile(&cpus, 50),
        memory_peak_max: figures.iter().map(|f| f.memory_peak).max().unwrap_or(0),
    }))
}

/// Compute figures from the samples of one attempt. Empty input has no figures.
pub(crate) fn figures(samples: &[Sample]) -> Option<RunFigures> {
    let points = segments(samples, i64::MIN, false);
    let peaks = segments(samples, i64::MIN, true);
    let cpus: Vec<_> = points.iter().map(|point| point.0).collect();
    let weights: Vec<_> = points.iter().map(|point| point.2).collect();
    let sampled_memory_peak = peaks.iter().map(|point| point.1).max().unwrap_or(0);
    let mut throttled = HashMap::<&str, u64>::new();
    for sample in samples {
        if let Some(value) = sample.cpu_throttled_usec {
            throttled
                .entry(&sample.container.container_id)
                .and_modify(|old| *old = (*old).max(value))
                .or_insert(value);
        }
    }
    if cpus.is_empty() {
        return None;
    }
    Some(RunFigures {
        cpu_mean: weighted_mean(&cpus, &weights),
        cpu_median: weighted_percentile(&cpus, &weights, 50),
        cpu_p90: weighted_percentile(&cpus, &weights, 90),
        cpu_peak: peaks
            .iter()
            .map(|point| point.0)
            .reduce(f64::max)
            .unwrap_or(0.0),
        memory_peak: container_memory_peaks(samples).max(sampled_memory_peak),
        throttled_usec: throttled.values().copied().fold(0, u64::saturating_add),
        frozen_usec: 0,
        contended_share: None,
        memory_summed: true,
    })
}

/// Union of contended sample intervals, clipped to the attempt's wall time.
pub(crate) fn contended_share(
    samples: &[Sample],
    mut intervals: Vec<(i64, i64, bool)>,
    from: i64,
    to: i64,
    history: &wrq_core::AdmitByHistory,
) -> Option<f64> {
    let duration = u64::try_from(to.saturating_sub(from))
        .ok()
        .filter(|ms| *ms > 0)?;
    let mut ordered: Vec<_> = samples.iter().collect();
    ordered.sort_by_key(|sample| sample.ts_ms);
    let mut previous = HashMap::new();
    for sample in ordered {
        let prior = previous.insert(sample.container.container_id.as_str(), sample);
        if let Some((start, contended)) = prior
            .and_then(|prior| container_pressure(prior, sample, history.contention_container_pct))
        {
            intervals.push((start, sample.ts_ms, contended));
        }
    }
    intervals.sort_unstable();
    let (mut observed, mut stalled, mut stalled_until) = (false, 0, from);
    for (start, end, contended) in intervals {
        let (start, end) = (start.max(from), end.min(to));
        if start < end {
            observed = true;
            if contended {
                stalled += u64::try_from(end.saturating_sub(start.max(stalled_until))).unwrap_or(0);
                stalled_until = stalled_until.max(end);
            }
        }
    }
    observed.then(|| memory_as_float(stalled) / memory_as_float(duration))
}

fn container_pressure(prior: &Sample, sample: &Sample, pct: u32) -> Option<(i64, bool)> {
    let start = prior.ts_ms;
    let elapsed = u64::try_from(sample.ts_ms.saturating_sub(start)).ok()?;
    let stalled = sample
        .cpu_pressure_usec?
        .checked_sub(prior.cpu_pressure_usec?)?;
    // Convert elapsed milliseconds to microseconds and divide by 100 for the percentage.
    Some((
        start,
        u128::from(stalled) >= u128::from(elapsed) * 10 * u128::from(pct),
    ))
}

#[expect(
    clippy::cast_precision_loss,
    reason = "aggregate bytes are represented as floating point"
)]
fn memory_as_float(value: u64) -> f64 {
    value as f64
}

/// Highest aggregate CPU reading in a window, summing active containers.
pub(crate) fn live_cpu_peak(samples: &[Sample], from: i64) -> Option<f64> {
    aligned(samples, from, true)
        .into_iter()
        .map(|point| point.0)
        .reduce(f64::max)
}

/// The sum of each container's largest memory: its highest cgroup `memory.peak`, or its highest
/// sampled use when the kernel gave none. Containers that ran together may all have peaked at
/// once, so this is the most the job could have held; one that ended before another began only
/// makes it larger.
fn container_memory_peaks(samples: &[Sample]) -> u64 {
    let mut peaks = HashMap::<&str, (Option<u64>, u64)>::new();
    for sample in samples {
        let (cgroup, used) = peaks
            .entry(&sample.container.container_id)
            .or_insert((None, 0));
        *cgroup = (*cgroup).max(sample.memory_peak);
        *used = (*used).max(sample.memory_max.unwrap_or(sample.memory_usage));
    }
    peaks
        .values()
        .map(|(cgroup, used)| cgroup.unwrap_or(*used))
        .fold(0, u64::saturating_add)
}

/// Highest aggregate memory reading in a window, in bytes, summing active containers.
pub(crate) fn live_memory_peak(samples: &[Sample], from: i64) -> Option<u64> {
    aligned(samples, from, true)
        .into_iter()
        .map(|point| point.1)
        .max()
}

fn weighted_mean(values: &[f64], weights: &[u64]) -> f64 {
    let total = weights
        .iter()
        .map(|weight| memory_as_float(*weight))
        .sum::<f64>();
    values
        .iter()
        .zip(weights)
        .map(|(value, weight)| value * memory_as_float(*weight))
        .sum::<f64>()
        / total
}

fn weighted_percentile(values: &[f64], weights: &[u64], pct: usize) -> f64 {
    let mut pairs: Vec<_> = values
        .iter()
        .copied()
        .zip(weights.iter().copied())
        .filter(|(_, weight)| *weight > 0)
        .collect();
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let gcd = weights
        .iter()
        .copied()
        .filter(|w| *w > 0)
        .reduce(|mut a, mut b| {
            while b != 0 {
                (a, b) = (b, a % b);
            }
            a
        })
        .unwrap_or(1);
    let count: u64 = pairs.iter().map(|(_, weight)| weight / gcd).sum();
    let scaled = (pct.min(100) as u64) * count.saturating_sub(1);
    let find = |index: u64| {
        let mut seen = 0;
        for &(value, weight) in &pairs {
            seen += weight / gcd;
            if index < seen {
                return value;
            }
        }
        0.0
    };
    let low = find(scaled / 100);
    low + (find(scaled / 100 + 1) - low) * f64::from(u8::try_from(scaled % 100).unwrap_or(0))
        / 100.0
}

/// Integrate overlapping intervals, counting each instant once.
pub(crate) fn segments(samples: &[Sample], from: i64, peak: bool) -> Vec<(f64, u64, u64)> {
    let mut events = BTreeMap::<i64, Vec<(bool, &Sample)>>::new();
    for sample in samples {
        let duration = i64::try_from(sample.interval_ms.unwrap_or(5000)).unwrap_or(i64::MAX);
        if duration == 0 || sample.ts_ms < from {
            continue;
        }
        events
            .entry(sample.ts_ms.saturating_sub(duration))
            .or_default()
            .push((true, sample));
        events
            .entry(sample.ts_ms)
            .or_default()
            .push((false, sample));
    }
    let mut active = HashMap::<&str, &Sample>::new();
    let mut previous = None;
    let mut points = Vec::new();
    for (time, mut changes) in events {
        if let Some(start) = previous {
            if !active.is_empty() {
                let cpu = active
                    .values()
                    .map(|sample| {
                        if peak {
                            sample.cpu_max.unwrap_or(sample.cpu_usage)
                        } else {
                            sample.cpu_usage
                        }
                    })
                    .sum();
                let memory = active
                    .values()
                    .map(|sample| {
                        if peak {
                            sample.memory_max.unwrap_or(sample.memory_usage)
                        } else {
                            sample.memory_usage
                        }
                    })
                    .fold(0_u64, u64::saturating_add);
                points.push((cpu, memory, u64::try_from(time - start).unwrap_or(0)));
            }
        }
        changes.sort_by_key(|(start, _)| *start);
        for (start, sample) in changes {
            let id = sample.container.container_id.as_str();
            if start {
                active.insert(id, sample);
            } else if active
                .get(id)
                .is_some_and(|current| current.ts_ms == sample.ts_ms)
            {
                active.remove(id);
            }
        }
        previous = Some(time);
    }
    points
}

fn aligned(samples: &[Sample], from: i64, peak: bool) -> Vec<(f64, u64, u64)> {
    let mut times: BTreeMap<i64, Vec<&Sample>> = BTreeMap::new();
    for sample in samples {
        times.entry(sample.ts_ms).or_default().push(sample);
    }
    let mut active = HashMap::new();
    let mut points = Vec::with_capacity(times.len());
    for (time, entries) in times {
        active.retain(|_, sample: &mut &Sample| time.saturating_sub(sample.ts_ms) <= 10_000);
        for sample in &entries {
            active.insert(sample.container.container_id.as_str(), *sample);
        }
        let weight = entries
            .iter()
            .map(|sample| sample.interval_ms.unwrap_or(5000))
            .max()
            .unwrap_or(0);
        if time >= from && weight > 0 {
            let cpu = active
                .values()
                .map(|sample| {
                    if peak {
                        sample.cpu_max.unwrap_or(sample.cpu_usage)
                    } else {
                        sample.cpu_usage
                    }
                })
                .sum::<f64>();
            let memory = active
                .values()
                .map(|sample| {
                    if peak {
                        sample.memory_max.unwrap_or(sample.memory_usage)
                    } else {
                        sample.memory_usage
                    }
                })
                .fold(0_u64, u64::saturating_add);
            points.push((cpu, memory, weight));
        }
        for sample in entries {
            if sample.final_sample {
                active.remove(sample.container.container_id.as_str());
            }
        }
    }
    points
}
