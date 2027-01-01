//! Host CPU pressure from Linux PSI and loadavg.
//! Live pressure uses the same host CPU snapshot as the busy-time windows.

use std::{fs, path::Path, str::FromStr, time::Instant};
use wrq_core::CpuPressure;
use wrq_core::UnixMillis;

#[cfg(test)]
#[path = "tests/cpu_pressure_tests.rs"]
mod tests;

pub(crate) fn some_field<T: FromStr>(text: &str, key: &str) -> Option<T> {
    let mut fields = text
        .lines()
        .find_map(|line| line.strip_prefix("some "))?
        .split_whitespace();
    fields.find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then(|| value.parse().ok()).flatten()
    })
}

// Count the host's online CPUs, not the runner's affinity or quota. An unreadable
// counter on a CPU line invalidates its busy time, not its presence on the host.
pub(crate) fn online_cpus(stat: &str) -> Option<u32> {
    u32::try_from(
        stat.lines()
            .skip(1)
            .take_while(|line| line.starts_with("cpu"))
            .count(),
    )
    .ok()
}

pub(crate) fn host(proc: &Path, cpus: u32) -> Option<(CpuPressure, u64)> {
    let psi = fs::read_to_string(proc.join("pressure/cpu")).ok()?;
    let load = fs::read_to_string(proc.join("loadavg")).ok()?;
    let load1: f64 = load.split_whitespace().next()?.parse().ok()?;
    Some((
        CpuPressure {
            avg10: some_field(&psi, "avg10")?,
            avg60: some_field(&psi, "avg60")?,
            load1_per_cpu: load1 / f64::from(cpus.max(1)),
        },
        some_field(&psi, "total")?,
    ))
}

pub(crate) fn total(proc: &Path) -> Option<u64> {
    some_field(
        &fs::read_to_string(proc.join("pressure/cpu")).ok()?,
        "total",
    )
}

#[derive(Default)]
pub(crate) struct HostClock(Option<(u64, Instant, UnixMillis)>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HostInterval {
    pub start: UnixMillis,
    pub end: UnixMillis,
    pub elapsed_usec: u128,
    pub stalled_usec: u128,
}

impl HostInterval {
    pub(crate) fn append(&mut self, next: Self) {
        self.end = next.end;
        self.elapsed_usec += next.elapsed_usec;
        self.stalled_usec += next.stalled_usec;
    }

    pub(crate) fn segment(self) -> Option<crate::HostPressureSegment> {
        let share_ppm = u32::try_from(
            (self.stalled_usec * 1_000_000)
                .checked_div(self.elapsed_usec)?
                .min(1_000_000),
        )
        .ok()?;
        Some(crate::HostPressureSegment {
            start_ms: self.start.as_millis(),
            end_ms: self.end.as_millis(),
            share_ppm,
        })
    }
}

impl HostClock {
    pub(crate) fn observe(
        &mut self,
        total: Option<u64>,
        now: Instant,
        end: UnixMillis,
    ) -> Option<HostInterval> {
        let old = std::mem::replace(&mut self.0, total.map(|total| (total, now, end)));
        let (previous, at, start) = old?;
        let stalled_usec = u128::from(total?.checked_sub(previous)?);
        let elapsed_usec = now.duration_since(at).as_micros();
        (start < end && elapsed_usec > 0).then_some(HostInterval {
            start,
            end,
            elapsed_usec,
            stalled_usec,
        })
    }
}
