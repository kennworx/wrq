//! What the stats page needs of a job beyond its end: the CPU and memory it used, summed over
//! its attempts, and when it waited for memory or for CPUs. Only the last and the peak use were
//! kept before, and only the current waiting reason.
use crate::{Manager, Store};
use std::time::Duration;
use wrq_core::UnixMillis;

/// The longest stretch one sample stands for: a silence longer than this (a paused job, a
/// restart) is not counted as use.
const MAX_STEP: Duration = Duration::from_secs(30);
/// A waiting job is looked at this often.
const NOTE_EVERY: Duration = Duration::from_secs(5);
/// A wait last seen longer ago than this ended in between and a new span starts.
const WAIT_GAP: Duration = Duration::from_secs(60);
/// Spans kept per job, the newest.
const MAX_WAITS: usize = 200;

stored_record! {
    {
        /// A stretch of time a job waited, for memory or for CPUs.
        #[derive(Debug, Clone, PartialEq, Eq)]
    }
    pub(crate) struct Wait as WaitRecord : "Wait" {
        @[serde(rename = "from", with = "wrq_core::utc_millis")]
        pub from_ms: u64,
        @[serde(rename = "to", with = "wrq_core::utc_millis")]
        pub to_ms: u64,
        /// Waiting for memory; otherwise for CPUs.
        pub memory: bool,
    }
}

stored_record! {
    {
        /// A job's use and waits. A job that ran before this was kept has `used_at_ms` 0.
        #[derive(Debug, Clone, Default, PartialEq, Eq)]
    }
    pub(crate) struct Meter as MeterRecord : "Meter" {
        /// CPU-milliseconds used.
        pub cpu_ms: u64,
        /// MiB-milliseconds of memory in use.
        pub mem_mib_ms: u64,
        /// When the use was last added (Unix ms).
        @[serde(rename = "used_at", with = "wrq_core::utc_millis")]
        pub used_at_ms: u64,
        /// When the job's waiting reason was last looked at (Unix ms).
        @[serde(rename = "noted_at", with = "wrq_core::utc_millis")]
        pub noted_ms: u64,
        ~[serde(with = "crate::db_records::sequence")]
        pub waits: Vec<Wait>,
    }
}

impl Meter {
    /// Add the use read at `now`: `cpu_millis` thousandths of a CPU and `memory` bytes, held
    /// since the last sample.
    pub(crate) fn used(&mut self, now: u64, cpu_millis: u64, memory: u64) {
        let now = UnixMillis::from_millis(now);
        if self.used_at_ms != 0 {
            let step = now
                .saturating_duration_since(UnixMillis::from_millis(self.used_at_ms))
                .min(MAX_STEP);
            let millis = u64::try_from(step.as_millis()).unwrap_or(u64::MAX);
            self.cpu_ms = self
                .cpu_ms
                .saturating_add(cpu_millis.saturating_mul(millis) / 1000);
            self.mem_mib_ms = self
                .mem_mib_ms
                .saturating_add((memory >> 20).saturating_mul(millis));
        }
        self.used_at_ms = now.as_millis();
    }

    /// Note that the job waited for memory (or for CPUs) at `now`.
    pub(crate) fn waited(&mut self, now: UnixMillis, memory: bool) {
        self.noted_ms = now.as_millis();
        match self.waits.last_mut() {
            Some(last)
                if last.memory == memory
                    && now.saturating_duration_since(UnixMillis::from_millis(last.to_ms))
                        <= WAIT_GAP =>
            {
                last.to_ms = now.as_millis();
            }
            _ => {
                self.waits.push(Wait {
                    from_ms: now.as_millis(),
                    to_ms: now.as_millis(),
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

impl<S: Store> Manager<S> {
    /// Look at the reason of each waiting job not looked at lately and note memory and CPU waits.
    pub(crate) fn note_waits(&mut self, now: u64) {
        let now = UnixMillis::from_millis(now);
        for id in self.state.waiting_ids() {
            let key = id.to_string();
            let due = self.state.jobs.get(&key).is_some_and(|job| {
                now.saturating_duration_since(UnixMillis::from_millis(job.meter.noted_ms))
                    >= NOTE_EVERY
            });
            if !due {
                continue;
            }
            let memory = self.state.waiting_for(&id).as_deref().and_then(bound);
            if let Some(job) = self.state.jobs.get_mut(&key) {
                job.meter.noted_ms = now.as_millis();
                self.unsaved = true;
                if let Some(memory) = memory {
                    job.meter.waited(now, memory);
                }
            }
        }
    }
}
