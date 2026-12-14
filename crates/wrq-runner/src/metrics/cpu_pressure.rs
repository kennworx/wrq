use std::{fs, path::Path, str::FromStr, time::Instant};
use wrq_core::CpuPressure;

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

pub(crate) fn host(proc: &Path) -> Option<(CpuPressure, u64)> {
    let psi = fs::read_to_string(proc.join("pressure/cpu")).ok()?;
    let load = fs::read_to_string(proc.join("loadavg")).ok()?;
    let stat = fs::read_to_string(proc.join("stat")).ok()?;
    // Count the host's online CPUs, not the runner's affinity or quota.
    let cpus = u32::try_from(
        stat.lines()
            .skip(1)
            .take_while(|line| line.starts_with("cpu"))
            .count(),
    )
    .ok()?;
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
pub(crate) struct HostClock(Option<(u64, Instant, u64)>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HostInterval {
    pub start_ms: u64,
    pub end_ms: u64,
    pub elapsed_usec: u128,
    pub stalled_usec: u128,
}

impl HostInterval {
    pub(crate) fn append(&mut self, next: Self) {
        self.end_ms = next.end_ms;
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
            start_ms: self.start_ms,
            end_ms: self.end_ms,
            share_ppm,
        })
    }
}

impl HostClock {
    pub(crate) fn observe(
        &mut self,
        total: Option<u64>,
        now: Instant,
        end_ms: u64,
    ) -> Option<HostInterval> {
        let old = std::mem::replace(&mut self.0, total.map(|total| (total, now, end_ms)));
        let (previous, at, start_ms) = old?;
        let stalled_usec = u128::from(total?.checked_sub(previous)?);
        let elapsed_usec = now.duration_since(at).as_micros();
        (start_ms < end_ms && elapsed_usec > 0).then_some(HostInterval {
            start_ms,
            end_ms,
            elapsed_usec,
            stalled_usec,
        })
    }
}
