//! Minute history of the coordinator process and its thread groups.
use crate::{http_route_costs, thread_cpu::ThreadCpuReport};
use arc_swap::ArcSwapOption;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) const MINUTE: Duration = Duration::from_secs(60);
const MINUTE_MS: i64 = 60_000;
pub(crate) const DAY_MS: i64 = 86_400_000;
// Allow timestamp quantization, read jitter and ordinary clock slewing, not clock steps.
const CLOCK_TOLERANCE_MS: u128 = 100;
const EXITED: &str = "exited";

pub(crate) struct Recorder {
    path: PathBuf,
    snapshots: Arc<ArcSwapOption<crate::jobs::ListSnapshot>>,
    idle: Arc<crate::telemetry::idle::History>,
    build: String,
    seen_bucket: Option<i64>,
    baseline: Option<Boundary>,
}

struct Boundary {
    at: Instant,
    wall_ms: i64,
    report: ThreadCpuReport,
    routes: http_route_costs::Snapshot,
    busy: bool,
}

impl Boundary {
    fn covers_minute(&self, at: Instant, wall_ms: i64) -> bool {
        let elapsed_ms = at.duration_since(self.at).as_millis();
        let wall_elapsed_ms = u128::from(wall_ms.abs_diff(self.wall_ms));
        bucket(self.wall_ms).checked_add(MINUTE_MS) == Some(bucket(wall_ms))
            && (55_000..=65_000).contains(&elapsed_ms)
            && elapsed_ms.abs_diff(wall_elapsed_ms) <= CLOCK_TOLERANCE_MS
    }
}

fn bucket(ts_ms: i64) -> i64 {
    ts_ms.div_euclid(MINUTE_MS) * MINUTE_MS
}

impl Recorder {
    pub(crate) fn new(root: &Path, snapshots: &crate::http::ListSnapshots) -> Self {
        Self {
            path: root.join(crate::sample_store::FILE),
            snapshots: Arc::clone(&snapshots.snapshot),
            idle: Arc::clone(&snapshots.idle),
            build: crate::switch::running_version(),
            seen_bucket: None,
            baseline: None,
        }
    }

    pub(crate) fn due(&self, ts: i64) -> bool {
        self.seen_bucket != Some(bucket(ts))
    }

    pub(crate) fn observe(
        &mut self,
        at: Instant,
        ts: i64,
        report: &ThreadCpuReport,
        counts: &BTreeMap<String, usize>,
    ) -> anyhow::Result<()> {
        // Attachment only identifies the current bucket. A baseline starts on a crossing.
        if self.seen_bucket.replace(bucket(ts)).is_none() {
            return Ok(());
        }
        let activity = self.idle.take_activity();
        let boundary = Boundary {
            at,
            wall_ms: ts,
            report: report.clone(),
            routes: http_route_costs::snapshot(),
            busy: self
                .snapshots
                .load()
                .as_ref()
                .is_none_or(|snapshot| snapshot.has_work()),
        };
        let previous = self.baseline.replace(boundary);
        let (Some(previous), Some(current)) = (previous, &self.baseline) else {
            return Ok(());
        };
        if !previous.covers_minute(at, ts) {
            return Ok(());
        }
        let (process_cpu_ms, rows) = reconcile(&previous.report, report, counts);
        let paths = http_route_costs::minute_rows(&previous.routes, &current.routes);
        let minute = UsageMinute {
            ts_ms: bucket(previous.wall_ms),
            build: &self.build,
            process_cpu_ms,
            gauges: Gauges::read(counts.values().sum(), &self.snapshots),
            threads: &rows,
            paths: &paths,
        };
        if activity || previous.busy || current.busy {
            crate::sample_store::persist_runner_usage(&self.path, &minute)
        } else {
            self.idle.minute(minute.ts_ms, minute.live()?);
            Ok(())
        }
    }
}

pub(crate) struct UsageMinute<'a> {
    pub(crate) ts_ms: i64,
    pub(crate) build: &'a str,
    pub(crate) process_cpu_ms: u64,
    pub(crate) gauges: Gauges,
    pub(crate) threads: &'a Rows,
    pub(crate) paths: &'a [wrq_api::types::HttpRouteCost],
}

impl UsageMinute<'_> {
    fn live(&self) -> anyhow::Result<wrq_api::types::RunnerUsageMinute> {
        use wrq_api::types::{RunnerThreadMinute, RunnerUsageMinute};
        let mut thread_groups: Vec<_> = self
            .threads
            .iter()
            .map(|(name, &(cpu_ms, threads))| RunnerThreadMinute {
                thread: name.clone(),
                cpu_ms,
                threads: threads as u64,
            })
            .collect();
        thread_groups.sort_by(|a, b| b.cpu_ms.cmp(&a.cpu_ms).then(a.thread.cmp(&b.thread)));
        let mut paths = self.paths.to_vec();
        paths.sort_by(|a, b| {
            b.cpu_us
                .cmp(&a.cpu_us)
                .then(a.route.cmp(&b.route))
                .then(a.status_class.cmp(&b.status_class))
        });
        Ok(RunnerUsageMinute {
            sampled_at: wrq_core::format_utc_millis(self.ts_ms)
                .ok_or_else(|| anyhow::anyhow!("usage minute outside the UTC range"))?,
            build: self.build.to_owned(),
            process_cpu_ms: self.process_cpu_ms,
            rss_mib: self.gauges.rss_mib,
            threads: self.gauges.threads as u64,
            open_connections: self.gauges.open_connections.map(|n| n as u64),
            queue_waiting: self.gauges.queue_waiting.map(|n| n as u64),
            queue_running: self.gauges.queue_running.map(|n| n as u64),
            thread_groups,
            paths,
        })
    }
}

#[derive(Default)]
pub(crate) struct Gauges {
    pub(crate) rss_mib: Option<u64>,
    pub(crate) threads: usize,
    pub(crate) open_connections: Option<usize>,
    pub(crate) queue_waiting: Option<usize>,
    pub(crate) queue_running: Option<usize>,
}

impl Gauges {
    fn read(threads: usize, snapshots: &ArcSwapOption<crate::jobs::ListSnapshot>) -> Self {
        let snapshot = snapshots.load_full();
        Self {
            rss_mib: fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|status| crate::usage::kib_field(&status, "VmRSS:"))
                .map(|bytes| bytes >> 20),
            threads,
            open_connections: open_connections(),
            queue_waiting: snapshot.as_ref().map(|snapshot| snapshot.waiting_count()),
            queue_running: snapshot.as_ref().map(|snapshot| snapshot.running_count()),
        }
    }
}

/// TCP connections with a descriptor in this process, excluding listening sockets.
fn open_connections() -> Option<usize> {
    let inodes: BTreeSet<_> = fs::read_dir("/proc/self/fd")
        .ok()?
        .filter_map(|entry| {
            let target = fs::read_link(entry.ok()?.path()).ok()?;
            Some(
                target
                    .to_str()?
                    .strip_prefix("socket:[")?
                    .strip_suffix(']')?
                    .to_owned(),
            )
        })
        .collect();
    let tcp = fs::read_to_string("/proc/self/net/tcp").ok()?;
    let tcp6 = match fs::read_to_string("/proc/self/net/tcp6") {
        Ok(table) => table,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return None,
    };
    Some(
        tcp_inodes(&tcp)
            .chain(tcp_inodes(&tcp6))
            .filter(|inode| inodes.contains(*inode))
            .count(),
    )
}

fn tcp_inodes(table: &str) -> impl Iterator<Item = &str> {
    table.lines().skip(1).filter_map(|line| {
        let mut fields = line.split_whitespace();
        (fields.nth(3)? != "0A").then_some(())?;
        fields.nth(5)
    })
}

pub(crate) type Rows = BTreeMap<String, (u64, usize)>;

fn group(name: &str) -> &str {
    if name == EXITED {
        "exited (task)"
    } else {
        name
    }
}

fn reconcile(
    previous: &ThreadCpuReport,
    current: &ThreadCpuReport,
    counts: &BTreeMap<String, usize>,
) -> (u64, Rows) {
    let process = current
        .process
        .cpu_millis
        .saturating_sub(previous.process.cpu_millis);
    let previous: BTreeMap<_, _> = previous
        .threads
        .iter()
        .map(|row| (&row.name, row.cpu.cpu_millis))
        .collect();
    let mut rows = Rows::new();
    for (name, &count) in counts {
        rows.entry(group(name).into()).or_default().1 += count;
    }
    for row in &current.threads {
        let cpu = row
            .cpu
            .cpu_millis
            .saturating_sub(previous.get(&row.name).copied().unwrap_or(0));
        if cpu > 0 {
            rows.entry(group(&row.name).into()).or_default().0 += cpu;
        }
    }
    let observed = rows.values().map(|&(cpu, _)| cpu).sum();
    if observed > process {
        // Separate procfs reads and clock rounding can overstate the sum. Scale the
        // cumulative boundaries so even after rounding the rows sum to the exact total.
        let mut cumulative = 0;
        let mut allocated = 0;
        for (cpu, _) in rows.values_mut() {
            cumulative += *cpu;
            let scaled = u128::from(cumulative) * u128::from(process) / u128::from(observed);
            let end = u64::try_from(scaled).unwrap_or(process);
            *cpu = end - allocated;
            allocated = end;
        }
    }
    rows.insert(EXITED.into(), (process.saturating_sub(observed), 0));
    (process, rows)
}

#[cfg(test)]
#[path = "tests/runner_usage_tests.rs"]
mod tests;
