use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};
use wrq_core::{CpuId, CpuLoads};

const SHORT: Duration = Duration::from_secs(10);
const LONG: Duration = Duration::from_secs(60);
const MAX_GAP: Duration = Duration::from_millis(2500);

type Counters = BTreeMap<CpuId, [u64; 8]>;

fn counters(text: &str) -> Counters {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let id = fields.next()?.strip_prefix("cpu")?.parse().ok()?;
            let mut values = [0; 8];
            for value in &mut values {
                *value = fields.next()?.parse().ok()?;
            }
            // guest/guest_nice are already included in user/nice.
            Some((id, values))
        })
        .collect()
}

#[expect(
    clippy::cast_precision_loss,
    reason = "Only interval deltas in kernel ticks are converted"
)]
fn busy(before: &[u64; 8], after: &[u64; 8]) -> Option<f64> {
    let mut total = 0_u64;
    let mut idle = 0_u64;
    for (index, (before, after)) in before.iter().zip(after).enumerate() {
        let delta = after.checked_sub(*before)?;
        total = total.checked_add(delta)?;
        if matches!(index, 3 | 4) {
            idle += delta;
        }
    }
    (total != 0).then(|| 100.0 * (total - idle) as f64 / total as f64)
}

struct Interval {
    start: Instant,
    end: Instant,
    busy: BTreeMap<CpuId, f64>,
}

#[derive(Default)]
pub(crate) struct CpuLoadHistory {
    last: Option<(Instant, Counters)>,
    intervals: VecDeque<Interval>,
}

impl CpuLoadHistory {
    pub(crate) fn sample(&mut self, text: &str) {
        self.record(Instant::now(), counters(text));
    }

    fn record(&mut self, end: Instant, current: Counters) {
        if let Some((start, before)) = &self.last {
            let start = *start;
            let busy = if end - start <= MAX_GAP {
                current
                    .iter()
                    .filter_map(|(&id, after)| Some((id, busy(before.get(&id)?, after)?)))
                    .collect()
            } else {
                BTreeMap::new()
            };
            self.intervals.push_back(Interval { start, end, busy });
        }
        self.last = Some((end, current));
        while self
            .intervals
            .front()
            .is_some_and(|first| end - first.end >= LONG)
        {
            self.intervals.pop_front();
        }
    }

    pub(crate) fn window_end(&self) -> Option<Instant> {
        self.intervals.back().map(|last| last.end)
    }

    pub(crate) fn read(&self, now: Instant) -> CpuLoads {
        let Some(last) = self
            .intervals
            .back()
            .filter(|last| now - last.end <= MAX_GAP)
        else {
            return BTreeMap::new();
        };
        last.busy
            .keys()
            .filter_map(|&id| {
                Some((
                    id,
                    [
                        self.average(id, last.end, SHORT)?,
                        self.average(id, last.end, LONG)?,
                    ],
                ))
            })
            .collect()
    }

    fn average(&self, id: CpuId, end: Instant, window: Duration) -> Option<f64> {
        let start = end.checked_sub(window)?;
        let mut sum = 0.0;
        for interval in self.intervals.iter().rev() {
            let weight = interval.end - interval.start.max(start);
            sum += interval.busy.get(&id)? * weight.as_secs_f64();
            if interval.start <= start {
                return Some(sum / window.as_secs_f64());
            }
        }
        None
    }
}

#[cfg(test)]
#[path = "tests/cpu_load_tests.rs"]
mod tests;
