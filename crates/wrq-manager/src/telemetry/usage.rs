//! What the runner process uses of its own, so the owner sees it without Arcane: resident
//! memory, and CPU time (the process's and that of the `docker` calls it has waited for) averaged
//! over the time since the service began to count. Read from `/proc` on Linux; elsewhere there is nothing to read.
use serde::{Deserialize, Serialize};
use std::{sync::OnceLock, time::Instant};

/// The `/proc` interface counts CPU time in 1/100 s on every Linux, whatever the kernel's tick.
pub(crate) const TICKS_PER_SECOND: u64 = 100;

/// The runner's own use of the host, as of when it was read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnUsage {
    /// Resident memory.
    pub rss_bytes: u64,
    /// CPU time of the process and of the child processes it has waited for, since the count began.
    pub cpu_millis: u64,
    /// How long the count has run.
    pub running_ms: u64,
}

impl OwnUsage {
    /// The CPU used on average since the start, in tenths of a percent of one CPU.
    #[must_use]
    pub fn cpu_tenths(&self) -> u64 {
        (self.cpu_millis * 1000)
            .checked_div(self.running_ms)
            .unwrap_or(0)
    }

    /// The line `wrq status --runner` and the page's footer show.
    #[must_use]
    pub fn line(&self) -> String {
        let (mib_tenths, cpu) = ((self.rss_bytes * 10) >> 20, self.cpu_tenths());
        let minutes = self.running_ms / 60_000;
        format!(
            "runner uses {}.{} MiB and {}.{}% CPU averaged over {}h {:02}m",
            mib_tenths / 10,
            mib_tenths % 10,
            cpu / 10,
            cpu % 10,
            minutes / 60,
            minutes % 60
        )
    }
}

/// When the figures began to count: the process's CPU time then, and the clock. `/proc/uptime` and
/// the process's start time disagree in a container whose uptime is virtualised, so the average
/// runs from here and not from the process's start.
static SINCE: OnceLock<(Instant, u64)> = OnceLock::new();

/// Start counting the average from now, unless it began already. A service calls it as it starts.
pub fn begin() {
    let _ = since();
}

fn since() -> &'static (Instant, u64) {
    SINCE.get_or_init(|| (Instant::now(), read().map_or(0, |(_, cpu)| cpu)))
}

/// This process's use now; `None` where `/proc` does not answer.
#[must_use]
pub fn own() -> Option<OwnUsage> {
    let (rss_bytes, cpu_millis) = read()?;
    let (began, cpu_then) = since();
    Some(OwnUsage {
        rss_bytes,
        cpu_millis: cpu_millis.saturating_sub(*cpu_then),
        running_ms: u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

fn read() -> Option<(u64, u64)> {
    let read = |name: &str| std::fs::read_to_string(format!("/proc/self/{name}")).ok();
    parse(&read("status")?, &read("stat")?)
}

/// A `kB` figure of `/proc/self/status` (`VmRSS:`, `VmHWM:`) in bytes.
pub(crate) fn kib_field(status: &str, name: &str) -> Option<u64> {
    let line = status.lines().find_map(|line| line.strip_prefix(name))?;
    Some(line.split_whitespace().next()?.parse::<u64>().ok()? * 1024)
}

/// Resident bytes, and CPU milliseconds of the process and of the children it has waited for.
pub(crate) fn parse(status: &str, stat: &str) -> Option<(u64, u64)> {
    // The fields after the name, which is in parentheses and may hold spaces: `state` is field 3.
    let fields: Vec<u64> = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .skip(1)
        .map(|field| field.parse().unwrap_or(0))
        .collect();
    // utime, stime, cutime and cstime are fields 14 to 17.
    let ticks = (14..=17)
        .map(|field| fields.get(field - 4).copied())
        .sum::<Option<u64>>()?;
    Some((
        kib_field(status, "VmRSS:")?,
        ticks * 1000 / TICKS_PER_SECOND,
    ))
}
