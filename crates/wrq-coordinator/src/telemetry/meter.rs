//! What the stats page needs of a job beyond its end: the CPU and memory it used, summed over
//! its attempts, and when it waited for memory or for CPUs. Only the last and the peak use were
//! kept before, and only the current waiting reason.
use crate::{Coordinator, Store};
use serde::{Deserialize, Serialize};

/// The longest stretch one sample stands for: a silence longer than this (a paused job, a
/// restart) is not counted as use.
pub(crate) const MAX_STEP_MS: u64 = 30_000;
/// A waiting job is looked at this often.
const NOTE_EVERY_MS: u64 = 5_000;
/// A wait last seen longer ago than this ended in between and a new span starts.
const WAIT_GAP_MS: u64 = 60_000;
/// Spans kept per job, the newest.
const MAX_WAITS: usize = 200;

/// A stretch of time a job waited, for memory or for CPUs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Wait {
    pub from_ms: u64,
    pub to_ms: u64,
    /// Waiting for memory; otherwise for CPUs.
    pub memory: bool,
}

/// A job's use and waits. A job that ran before this was kept has `used_at_ms` 0.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Meter {
    /// CPU-milliseconds used.
    pub cpu_ms: u64,
    /// MiB-milliseconds of memory in use.
    pub mem_mib_ms: u64,
    /// When the use was last added (Unix ms).
    pub used_at_ms: u64,
    /// When the job's waiting reason was last looked at (Unix ms).
    pub noted_ms: u64,
    pub waits: Vec<Wait>,
}

impl Meter {
    /// Add the use read at `now`: `cpu_millis` thousandths of a CPU and `memory` bytes, held
    /// since the last sample.
    pub(crate) fn used(&mut self, now: u64, cpu_millis: u64, memory: u64) {
        if self.used_at_ms != 0 {
            let step = now.saturating_sub(self.used_at_ms).min(MAX_STEP_MS);
            self.cpu_ms = self
                .cpu_ms
                .saturating_add(cpu_millis.saturating_mul(step) / 1000);
            self.mem_mib_ms = self
                .mem_mib_ms
                .saturating_add((memory >> 20).saturating_mul(step));
        }
        self.used_at_ms = now;
    }

    /// Note that the job waited for memory (or for CPUs) at `now`.
    pub(crate) fn waited(&mut self, now: u64, memory: bool) {
        self.noted_ms = now;
        match self.waits.last_mut() {
            Some(last)
                if last.memory == memory && now.saturating_sub(last.to_ms) <= WAIT_GAP_MS =>
            {
                last.to_ms = now;
            }
            _ => {
                self.waits.push(Wait {
                    from_ms: now,
                    to_ms: now,
                    memory,
                });
                if self.waits.len() > MAX_WAITS {
                    self.waits.remove(0);
                }
            }
        }
    }
}

/// Whether a waiting reason is memory (true) or CPUs (false); none for any other. A pool joins
/// one reason per host, in host-name order, so the memory reason counts wherever it stands.
pub(crate) fn bound(reason: &str) -> Option<bool> {
    if reason.contains("memory (") {
        Some(true)
    } else {
        reason.contains("CPUs").then_some(false)
    }
}

impl<S: Store> Coordinator<S> {
    /// Look at the reason of each waiting job not looked at lately and note memory and CPU waits.
    pub(crate) fn note_waits(&mut self, now: u64) {
        for id in self.state.waiting_ids() {
            let key = id.to_string();
            let due = self
                .state
                .jobs
                .get(&key)
                .is_some_and(|job| now.saturating_sub(job.meter.noted_ms) >= NOTE_EVERY_MS);
            if !due {
                continue;
            }
            let memory = self.state.waiting_for(&id).as_deref().and_then(bound);
            if let Some(job) = self.state.jobs.get_mut(&key) {
                job.meter.noted_ms = now;
                self.unsaved = true;
                if let Some(memory) = memory {
                    job.meter.waited(now, memory);
                }
            }
        }
    }
}
