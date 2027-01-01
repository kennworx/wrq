//! Process-local history for Stats. Equal idle gauges share one set of figures, but
//! keep each sampling time so that partial windows count the same readings as active hosts.

use crate::{allocation_snapshot::AllocationSnapshot, sample_store::AllocationRecord};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use wrq_api::types::RunnerUsageMinute;

#[derive(Default)]
pub(crate) struct History {
    allocations: Mutex<VecDeque<Span>>,
    minutes: Mutex<BTreeMap<i64, Arc<RunnerUsageMinute>>>,
    active: AtomicBool,
}

struct Span {
    times: VecDeque<u64>,
    rows: Vec<AllocationSnapshot>,
}

impl History {
    // Observe every publication, including jobs that finish between two CPU samples.
    pub(crate) fn published(&self, snapshot: &crate::jobs::ListSnapshot) {
        if snapshot.has_work() {
            self.active.store(true, Ordering::Release);
        }
    }

    pub(crate) fn take_activity(&self) -> bool {
        self.active.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn minute(&self, ts: i64, minute: RunnerUsageMinute) {
        let mut minutes = self
            .minutes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cutoff = ts.saturating_sub(crate::runner_usage::DAY_MS);
        while minutes
            .first_key_value()
            .is_some_and(|(&time, _)| time <= cutoff)
        {
            minutes.pop_first();
        }
        minutes.entry(ts).or_insert_with(|| Arc::new(minute));
    }

    pub(crate) fn latest(&self) -> Option<Arc<RunnerUsageMinute>> {
        self.minutes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last_key_value()
            .map(|(_, m)| Arc::clone(m))
    }

    pub(crate) fn minutes(&self, start: i64, end: i64) -> Vec<Arc<RunnerUsageMinute>> {
        self.minutes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .range(start..end)
            .map(|(_, m)| Arc::clone(m))
            .collect()
    }

    pub(super) fn record(
        &self,
        mut rows: Vec<AllocationSnapshot>,
        now: u64,
        cutoff: u64,
        new_span: bool,
    ) {
        // Stats never attributes pool contention without an admitted attempt.
        for row in &mut rows {
            row.ts_ms = 0;
            row.host.pool_loads = None;
        }
        let mut spans = self
            .allocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while let Some(span) = spans.front_mut() {
            let expired = span.times.partition_point(|&time| time < cutoff);
            span.times.drain(..expired);
            if !span.times.is_empty() {
                break;
            }
            spans.pop_front();
        }
        if rows.is_empty() {
            return;
        }
        if let Some(span) = spans.back_mut().filter(|s| !new_span && s.rows == rows) {
            let index = span.times.partition_point(|&t| t < now);
            if span.times.get(index) != Some(&now) {
                span.times.insert(index, now);
            }
        } else {
            spans.push_back(Span {
                times: VecDeque::from([now]),
                rows,
            });
        }
    }

    pub(crate) fn allocations(
        &self,
        from: u64,
        to: u64,
    ) -> (Option<u64>, Vec<(AllocationRecord, usize)>) {
        let spans = self
            .allocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut result = Vec::new();
        for span in spans.iter() {
            let first = span.times.partition_point(|&time| time < from);
            let end = span.times.partition_point(|&time| time <= to);
            if first >= end {
                continue;
            }
            let ts_ms = *span.times.get(first).expect("nonempty interval");
            for row in &span.rows {
                let mut add = |scope: &str,
                               figures: &crate::allocation_snapshot::AllocationFigures,
                               host: bool| {
                    result.push((
                        AllocationRecord {
                            ts_ms,
                            host_name: row.host_name.clone(),
                            scope: scope.into(),
                            figures: figures.clone(),
                            cpu_waiting: host.then_some(row.cpu_waiting),
                            memory_waiting: host.then_some(row.memory_waiting),
                        },
                        end - first,
                    ));
                };
                add("host", &row.host, true);
                if let Some(pool) = &row.pool {
                    add("pool", pool, false);
                }
            }
        }
        (
            spans.front().and_then(|span| span.times.front().copied()),
            result,
        )
    }
}
