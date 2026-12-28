//! Bounded recent container durations, retained with the coordinator state.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};

const MAX_NAMES: usize = 256;
const MAX_SAMPLES: usize = 20;

/// Last 20 durations for at most 256 names; a new name evicts the least recently recorded name.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct DurationHistory {
    next: u64,
    names: BTreeMap<String, Durations>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Durations {
    updated: u64,
    durations: Vec<Duration>,
}

impl DurationHistory {
    pub(crate) fn record_settled(&mut self, job: &crate::Job, before: wrq_runner::Phase) {
        if before != wrq_runner::Phase::Ended
            && job.phase == wrq_runner::Phase::Ended
            && job.tla.is_none()
        {
            if let Some((started, ended)) = job
                .attempt
                .as_ref()
                .and_then(|attempt| attempt.ended_ms.map(|ended| (attempt.started_ms, ended)))
            {
                self.record(&job.name, ended.saturating_sub(started) / 1000);
            }
        }
    }

    pub(crate) fn record(&mut self, name: &str, seconds: u64) {
        if !self.names.contains_key(name) && self.names.len() >= MAX_NAMES {
            if let Some(oldest) = self
                .names
                .iter()
                .min_by_key(|(_, data)| data.updated)
                .map(|(name, _)| name.clone())
            {
                self.names.remove(&oldest);
            }
        }
        self.next = self.next.saturating_add(1);
        let durations = self.names.entry(name.into()).or_insert_with(|| Durations {
            updated: 0,
            durations: Vec::new(),
        });
        durations.updated = self.next;
        if durations.durations.len() == MAX_SAMPLES {
            durations.durations.remove(0);
        }
        durations.durations.push(Duration::from_secs(seconds));
    }

    pub(crate) fn recent_durations(&self, name: &str) -> &[Duration] {
        self.names.get(name).map_or(&[], |entry| &entry.durations)
    }
}
