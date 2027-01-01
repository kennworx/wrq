//! Per-CPU busy time from consecutive Linux counters.
//! Each CPU keeps one queue of intervals shared by its two rolling averages.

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

// Fixed-point fractions keep subtraction exact when the last busy interval expires.
// Even one busy tick in a u64 total is nonzero; 60 seconds in nanoseconds fits easily.
const ONE_CPU: u128 = 1 << 64;

fn busy(before: &[u64; 8], after: &[u64; 8]) -> Option<u128> {
    let mut total = 0_u64;
    let mut idle = 0_u64;
    for (index, (before, after)) in before.iter().zip(after).enumerate() {
        let delta = after.checked_sub(*before)?;
        total = total.checked_add(delta)?;
        if matches!(index, 3 | 4) {
            idle += delta;
        }
    }
    (u128::from(total - idle) * ONE_CPU).checked_div(u128::from(total))
}

struct Interval {
    elapsed: Duration,
    busy: u128,
}

// Keep the oldest overlapping interval whole. Only the read clips its leading edge,
// so each interval enters and leaves each sum exactly once.
#[derive(Default)]
struct Window {
    count: usize,
    elapsed: Duration,
    busy_ns: u128,
}

impl Window {
    fn advance(&mut self, intervals: &VecDeque<Interval>, width: Duration) {
        let next = &intervals[intervals.len() - 1];
        self.count += 1;
        self.elapsed += next.elapsed;
        self.busy_ns += next.busy * next.elapsed.as_nanos();
        loop {
            let first = &intervals[intervals.len() - self.count];
            if self.elapsed < width + first.elapsed {
                break;
            }
            self.count -= 1;
            self.elapsed -= first.elapsed;
            self.busy_ns -= first.busy * first.elapsed.as_nanos();
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Round fixed-point busy time only when returning a percentage"
    )]
    fn average(&self, intervals: &VecDeque<Interval>, width: Duration) -> Option<f64> {
        let excess = self.elapsed.checked_sub(width)?;
        let first = &intervals[intervals.len() - self.count];
        let busy = self.busy_ns - first.busy * excess.as_nanos();
        Some((busy * 100) as f64 / (width.as_nanos() * ONE_CPU) as f64)
    }
}

#[derive(Default)]
struct Cpu {
    counters: [u64; 8],
    intervals: VecDeque<Interval>,
    short: Window,
    long: Window,
}

impl Cpu {
    fn update(&mut self, elapsed: Duration, counters: [u64; 8]) {
        let Some(busy) = busy(&self.counters, &counters) else {
            *self = Self {
                counters,
                ..Self::default()
            };
            return;
        };
        self.counters = counters;
        self.intervals.push_back(Interval { elapsed, busy });
        self.short.advance(&self.intervals, SHORT);
        self.long.advance(&self.intervals, LONG);
        self.intervals
            .drain(..self.intervals.len() - self.long.count);
    }

    fn averages(&self) -> Option<[f64; 2]> {
        let long = self.long.average(&self.intervals, LONG)?;
        Some([self.short.average(&self.intervals, SHORT)?, long])
    }
}

#[derive(Default)]
pub(crate) struct CpuLoadHistory {
    last: Option<Instant>,
    window_end: Option<Instant>,
    cpus: BTreeMap<CpuId, Cpu>,
}

impl CpuLoadHistory {
    pub(crate) fn sample(&mut self, text: &str) {
        self.record(Instant::now(), counters(text));
    }

    fn record(&mut self, end: Instant, mut current: Counters) {
        if let Some(start) = self.last.replace(end) {
            self.window_end = Some(end);
            let elapsed = end - start;
            if elapsed > MAX_GAP {
                self.cpus.clear();
            } else {
                self.cpus.retain(|id, cpu| {
                    let Some(counters) = current.remove(id) else {
                        return false;
                    };
                    cpu.update(elapsed, counters);
                    true
                });
            }
        }
        // New or returning CPUs need a baseline before their first interval.
        for (id, counters) in current {
            self.cpus.insert(
                id,
                Cpu {
                    counters,
                    ..Cpu::default()
                },
            );
        }
    }

    pub(crate) fn window_end(&self) -> Option<Instant> {
        self.window_end
    }

    pub(crate) fn read(&self, now: Instant) -> CpuLoads {
        if self.window_end.is_none_or(|end| now - end > MAX_GAP) {
            return BTreeMap::new();
        }
        self.cpus
            .iter()
            .filter_map(|(&id, cpu)| Some((id, cpu.averages()?)))
            .collect()
    }
}

#[cfg(test)]
#[path = "tests/cpu_load_tests.rs"]
mod tests;
