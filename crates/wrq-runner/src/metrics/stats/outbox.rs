//! Per-container sample cadence and bounded observation outboxes.
//! Aggregates readings and flushes final intervals when containers or attempts end.

use super::{docker, HashMap, Mutex, PoisonError, Reading, SamplePool};
use std::time::Duration;
use wrq_core::UnixMillis;

/// Per-container cadence and the latest reading for a final sample.
#[derive(Default)]
pub(super) struct SampleClock {
    pub(super) count: u8,
    pub(super) cpu_sum: u128,
    pub(super) memory_sum: u128,
    pub(super) cpu_max: u64,
    pub(super) memory_max: u64,
    pub(super) last: crate::WireSample,
    pub(super) placement: Option<SamplePool>,
    pub(super) host_intervals: Vec<crate::cpu_pressure::HostInterval>,
}

impl SampleClock {
    pub(super) fn add(
        &mut self,
        sample: crate::WireSample,
        host: Option<crate::cpu_pressure::HostInterval>,
    ) {
        self.cpu_sum += u128::from(sample.cpu_usage);
        self.memory_sum += u128::from(sample.memory_usage);
        self.cpu_max = self.cpu_max.max(sample.cpu_usage);
        self.memory_max = self.memory_max.max(sample.memory_usage);
        let kept = self.last.usage_usec;
        self.last = sample;
        self.last.usage_usec = self.last.usage_usec.or(kept);
        self.count += 1;
        if let Some(next) = host {
            if let Some(last) = self
                .host_intervals
                .last_mut()
                .filter(|last| last.end == next.start)
            {
                last.append(next);
            } else {
                self.host_intervals.push(next);
            }
        }
    }

    pub(super) fn sample(&self) -> crate::WireSample {
        let mut sample = self.last.clone();
        if self.count > 0 {
            let count = u64::from(self.count);
            sample.cpu_usage = u64::try_from(self.cpu_sum / u128::from(count)).unwrap_or(u64::MAX);
            sample.memory_usage =
                u64::try_from(self.memory_sum / u128::from(count)).unwrap_or(u64::MAX);
            sample.cpu_max = Some(self.cpu_max);
            sample.memory_max = Some(self.memory_max);
            sample.reading_count = Some(count);
            sample.interval_ms = Some(crate::runner::millis(Duration::from_secs(count)));
        } else {
            // Preserve the final cumulative counter without counting the interval twice.
            sample.reading_count = Some(0);
            sample.interval_ms = Some(0);
        }
        sample.host_cpu_pressure = self
            .host_intervals
            .iter()
            .filter_map(|interval| interval.segment())
            .collect();
        sample
    }

    pub(super) fn reset(&mut self) {
        self.count = 0;
        self.cpu_sum = 0;
        self.memory_sum = 0;
        self.cpu_max = 0;
        self.memory_max = 0;
        self.host_intervals.clear();
    }
}

/// The most samples one attempt keeps for the coordinator, the oldest dropped first: hours of one
/// container's, while a coordinator collects them every few seconds.
pub(super) const OUTBOX_CAP: usize = 2048;

pub(super) fn push(
    outbox: &mut HashMap<String, Vec<crate::WireSample>>,
    job: &str,
    sample: crate::WireSample,
) {
    let waiting = outbox.entry(job.to_owned()).or_default();
    if waiting.len() >= OUTBOX_CAP {
        waiting.remove(0);
    }
    waiting.push(sample);
}

/// Samples waiting for the coordinator to take them with its next observation of their attempt.
#[derive(Default)]
pub(crate) struct SampleOutbox {
    pub(super) clocks: Mutex<HashMap<String, SampleClock>>,
    pub(super) outbox: Mutex<HashMap<String, Vec<crate::WireSample>>>,
    pub(super) dropped: Mutex<u64>,
}

impl SampleOutbox {
    pub(crate) fn record(
        &self,
        container: &docker::RunningJob,
        reading: &Reading,
        at: UnixMillis,
        host: Option<crate::cpu_pressure::HostInterval>,
        placement: Option<SamplePool>,
    ) {
        let mut clocks = self.clocks.lock().unwrap_or_else(PoisonError::into_inner);
        let clock = clocks.entry(container.id.clone()).or_default();
        // A CPU reading is a delta from the preceding cgroup read. Endpoint placement
        // alone is insufficient, even if the entire move fell between two sampler passes.
        let pool = placement.filter(|pool| {
            clock.placement == Some(*pool)
                || (clock.last.container_id.is_empty() && matches!(pool, SamplePool::Launch(_)))
        });
        clock.placement = placement;
        let sample = crate::WireSample {
            container_id: container.id.clone(),
            job_id: container.job.clone(),
            service: container.service.clone(),
            kind: container.kind.clone(),
            pool: pool.map(|pool| pool.name().to_owned()),
            ts_ms: at.as_millis(),
            cpu_usage: reading.cpu_millis,
            memory_usage: reading.memory,
            usage_usec: reading.cpu_usage_usec,
            throttled_usec: reading.cpu_throttled_usec,
            cpu_pressure_usec: reading.cpu_pressure_usec,
            host_cpu_pressure: Vec::new(),
            memory_peak: reading.memory_peak,
            cpu_max: None,
            memory_max: None,
            reading_count: None,
            interval_ms: None,
            final_sample: false,
        };
        if clock.count > 0 && clock.last.pool != sample.pool {
            self.flush(clock);
        }
        clock.add(sample, host);
        if clock.count == 10 {
            self.flush(clock);
        }
    }

    pub(super) fn flush(&self, clock: &mut SampleClock) {
        let sample = clock.sample();
        clock.last = sample.clone();
        clock.reset();
        if sample.job_id.is_empty() {
            *self.dropped.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        } else {
            let job = sample.job_id.clone();
            let mut outbox = self.outbox.lock().unwrap_or_else(PoisonError::into_inner);
            push(&mut outbox, &job, sample);
        }
    }

    /// Mark containers absent from a successful running listing as finished.
    pub(crate) fn finish_missing(&self, running: &[docker::RunningJob]) {
        let mut clocks = self.clocks.lock().unwrap_or_else(PoisonError::into_inner);
        let ended: Vec<_> = clocks
            .keys()
            .filter(|id| !running.iter().any(|job| &job.id == *id))
            .cloned()
            .collect();
        let mut outbox = self.outbox.lock().unwrap_or_else(PoisonError::into_inner);
        for id in ended {
            if let Some(clock) = clocks.remove(&id) {
                let mut sample = clock.sample();
                sample.final_sample = true;
                if !sample.job_id.is_empty() {
                    let job = sample.job_id.clone();
                    push(&mut outbox, &job, sample);
                }
            }
        }
    }

    pub(crate) fn finish_job(&self, job: &str) {
        let mut clocks = self.clocks.lock().unwrap_or_else(PoisonError::into_inner);
        let ended: Vec<_> = clocks
            .iter()
            .filter(|(_, clock)| clock.last.job_id == job)
            .map(|(id, _)| id.clone())
            .collect();
        let mut outbox = self.outbox.lock().unwrap_or_else(PoisonError::into_inner);
        for id in ended {
            if let Some(clock) = clocks.remove(&id) {
                let mut sample = clock.sample();
                sample.final_sample = true;
                push(&mut outbox, job, sample);
            }
        }
    }

    /// Takes the samples of attempt `job` waiting for the coordinator.
    pub(crate) fn drain(&self, job: &str) -> Vec<crate::WireSample> {
        self.outbox
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(job)
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn dropped(&self) -> u64 {
        *self.dropped.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
