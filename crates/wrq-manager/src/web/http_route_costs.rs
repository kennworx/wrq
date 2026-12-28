//! Process-lifetime HTTP handler costs. Only static route templates are retained.

use std::{
    sync::atomic::{
        AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    },
    time::{Duration, Instant},
};
use wrq_api::types::HttpRouteCost;

const STATUS_CLASSES: [&str; 6] = ["1xx", "2xx", "3xx", "4xx", "5xx", "other"];
static UNKNOWN: Route = Route::new("<unknown>");
static HISTORY_SERIES: Route = Route::new("/api/v1/history/runs/{id}/series");
static ATTEMPT_LOG: Route = Route::new("/api/v1/jobs/{id}/attempts/{n}/log");

// Exact paths in the generated adapter and handwritten router, in lexical order.
static EXACT: [Route; 48] = [
    Route::new("/"),
    Route::new("/api/v1/client/cancel"),
    Route::new("/api/v1/client/cancel-all"),
    Route::new("/api/v1/client/capabilities"),
    Route::new("/api/v1/client/freeze"),
    Route::new("/api/v1/client/hold"),
    Route::new("/api/v1/client/lease"),
    Route::new("/api/v1/client/ls"),
    Route::new("/api/v1/client/pause"),
    Route::new("/api/v1/client/priority"),
    Route::new("/api/v1/client/queue-hold"),
    Route::new("/api/v1/client/queue-release"),
    Route::new("/api/v1/client/queue-status"),
    Route::new("/api/v1/client/release"),
    Route::new("/api/v1/client/reload"),
    Route::new("/api/v1/client/replay"),
    Route::new("/api/v1/client/resume"),
    Route::new("/api/v1/client/runs"),
    Route::new("/api/v1/client/series"),
    Route::new("/api/v1/client/status"),
    Route::new("/api/v1/client/submit"),
    Route::new("/api/v1/client/submit-from"),
    Route::new("/api/v1/client/unfreeze"),
    Route::new("/api/v1/client/update"),
    Route::new("/api/v1/client/update/progress"),
    Route::new("/api/v1/client/version"),
    Route::new("/api/v1/client/versions"),
    Route::new("/api/v1/client/wait"),
    Route::new("/api/v1/config"),
    Route::new("/api/v1/history"),
    Route::new("/api/v1/history/runs"),
    Route::new("/api/v1/hosts"),
    Route::new("/api/v1/jobs"),
    Route::new("/api/v1/ledger"),
    Route::new("/api/v1/queue"),
    Route::new("/api/v1/queue/hold"),
    Route::new("/api/v1/queue/release"),
    Route::new("/api/v1/stats"),
    Route::new("/api/v1/status"),
    Route::new("/config"),
    Route::new("/download/wrq"),
    Route::new("/download/wrq.sha256"),
    Route::new("/ended"),
    Route::new("/hosts"),
    Route::new("/stats"),
    Route::new("/stats/quint"),
    Route::new("/stats/tla"),
    Route::new("/updates"),
];

static JOB_SUFFIXES: [(&str, Route); 15] = [
    ("", Route::new("/api/v1/jobs/{id}")),
    ("build-log", Route::new("/api/v1/jobs/{id}/build-log")),
    ("cancel", Route::new("/api/v1/jobs/{id}/cancel")),
    ("comparison", Route::new("/api/v1/jobs/{id}/comparison")),
    ("freeze", Route::new("/api/v1/jobs/{id}/freeze")),
    ("hold", Route::new("/api/v1/jobs/{id}/hold")),
    ("log", Route::new("/api/v1/jobs/{id}/log")),
    ("log/raw", Route::new("/api/v1/jobs/{id}/log/raw")),
    ("log/search", Route::new("/api/v1/jobs/{id}/log/search")),
    ("pause", Route::new("/api/v1/jobs/{id}/pause")),
    ("priority", Route::new("/api/v1/jobs/{id}/priority")),
    ("release", Route::new("/api/v1/jobs/{id}/release")),
    ("resume", Route::new("/api/v1/jobs/{id}/resume")),
    ("tail", Route::new("/api/v1/jobs/{id}/tail")),
    ("unfreeze", Route::new("/api/v1/jobs/{id}/unfreeze")),
];

static PAGES: [(&str, Route); 5] = [
    ("/assets/", Route::new("/assets/{name}")),
    ("/jobs/", Route::new("/jobs/{id}")),
    ("/stats/job/", Route::new("/stats/job/{project}/{name}")),
    ("/stats/quint/", Route::new("/stats/quint/{project}")),
    ("/stats/tla/", Route::new("/stats/tla/{project}")),
];

fn route(url: &str) -> &'static Route {
    let path = url.split_once('?').map_or(url, |(path, _)| path);
    if let Ok(i) = EXACT.binary_search_by(|route| route.label.cmp(path)) {
        return EXACT.get(i).unwrap_or(&UNKNOWN);
    }
    if let Some(rest) = path.strip_prefix("/api/v1/jobs/") {
        return job_route(rest);
    }
    if path
        .strip_prefix("/api/v1/history/runs/")
        .is_some_and(|rest| rest.ends_with("/series"))
    {
        return &HISTORY_SERIES;
    }
    page_route(path)
}

fn job_route(rest: &str) -> &'static Route {
    let (id, suffix) = rest.split_once('/').unwrap_or((rest, ""));
    if id.is_empty() {
        return &UNKNOWN;
    }
    if let Some((_, "log")) = suffix
        .strip_prefix("attempts/")
        .and_then(|rest| rest.split_once('/'))
    {
        return &ATTEMPT_LOG;
    }
    JOB_SUFFIXES
        .iter()
        .find(|(key, _)| *key == suffix)
        .map_or(&UNKNOWN, |(_, route)| route)
}

fn page_route(path: &str) -> &'static Route {
    if crate::http::page_path(path).is_none() {
        return &UNKNOWN;
    }
    PAGES
        .iter()
        .find(|(prefix, _)| path.starts_with(prefix))
        .map_or(&UNKNOWN, |(_, route)| route)
}

struct Route {
    label: &'static str,
    counts: [Counts; STATUS_CLASSES.len()],
}

impl Route {
    const fn new(label: &'static str) -> Self {
        Self {
            label,
            counts: [const { Counts::new() }; STATUS_CLASSES.len()],
        }
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "the index is capped at the last status class"
    )]
    fn counts(&self, status: u16) -> &Counts {
        let class = (usize::from(status) / 100)
            .wrapping_sub(1)
            .min(STATUS_CLASSES.len() - 1);
        &self.counts[class]
    }
}

// Distinct status rows do not share cache lines. Report readers never acquire a lock.
#[repr(align(64))]
struct Counts {
    requests: AtomicU64,
    cpu_ns: AtomicU64,
    bytes: AtomicU64,
    latency: [AtomicU64; 65],
}

impl Counts {
    const fn new() -> Self {
        Self {
            requests: AtomicU64::new(0),
            cpu_ns: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            latency: [const { AtomicU64::new(0) }; 65],
        }
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "the bit width selects a bucket in 0..=64"
    )]
    fn record(&self, cpu_ns: u64, wall_us: u64, bytes: u64) {
        self.cpu_ns.fetch_add(cpu_ns, Relaxed);
        self.bytes.fetch_add(bytes, Relaxed);
        // Bucket zero is exactly zero; bucket n ends at 2^n - 1 µs.
        self.latency[wall_us.bit_width() as usize].fetch_add(1, Relaxed);
        self.requests.fetch_add(1, Release);
    }

    fn read(&self) -> Option<Reading> {
        let requests = self.requests.load(Acquire);
        (requests != 0).then(|| Reading {
            requests,
            cpu_ns: self.cpu_ns.load(Relaxed),
            bytes: self.bytes.load(Relaxed),
            latency: self.latency.each_ref().map(|n| n.load(Relaxed)),
        })
    }

    fn row(&self, route: &str, status_class: &str) -> Option<HttpRouteCost> {
        Some(self.read()?.row(route, status_class))
    }
}

pub(crate) struct Reading {
    requests: u64,
    cpu_ns: u64,
    bytes: u64,
    latency: [u64; 65],
}

impl Reading {
    fn delta(&self, prev: &Self) -> Self {
        let mut latency = self.latency;
        for (current, old) in latency.iter_mut().zip(prev.latency) {
            *current = current.saturating_sub(old);
        }
        Self {
            requests: self.requests.saturating_sub(prev.requests),
            cpu_ns: self.cpu_ns.saturating_sub(prev.cpu_ns),
            bytes: self.bytes.saturating_sub(prev.bytes),
            latency,
        }
    }

    fn row(&self, route: &str, status_class: &str) -> HttpRouteCost {
        // A writer can advance fields during the read. Rank against the observed histogram.
        let samples = if self.requests == 0 {
            0
        } else {
            self.latency.iter().sum::<u64>()
        };
        HttpRouteCost {
            route: route.to_owned(),
            status_class: status_class.to_owned(),
            requests: self.requests,
            cpu_us: self.cpu_ns / 1000,
            response_bytes: self.bytes,
            p50_us: percentile(&self.latency, samples - samples / 2),
            p99_us: percentile(&self.latency, samples - samples / 100),
        }
    }
}

type RouteKey = (&'static str, &'static str);
pub(crate) type Snapshot = std::collections::BTreeMap<RouteKey, Reading>;

pub(crate) fn minute_rows(previous: &Snapshot, current: &Snapshot) -> Vec<HttpRouteCost> {
    current
        .iter()
        .filter_map(|(&(route, class), reading)| {
            let delta;
            let reading = if let Some(old) = previous.get(&(route, class)) {
                // Stream bytes can arrive after the request's minute was recorded.
                if reading.requests <= old.requests && reading.bytes <= old.bytes {
                    return None;
                }
                delta = reading.delta(old);
                &delta
            } else {
                reading
            };
            Some(reading.row(route, class))
        })
        .collect()
}

fn percentile(latency: &[u64; 65], mut rank: u64) -> u64 {
    for (bucket, count) in latency.iter().copied().enumerate() {
        if rank <= count {
            return 1u64
                .checked_shl(u32::try_from(bucket).unwrap_or(64))
                .unwrap_or(0)
                .wrapping_sub(1);
        }
        rank -= count;
    }
    0
}

fn route_counts() -> impl Iterator<Item = (RouteKey, &'static Counts)> {
    let routes = EXACT
        .iter()
        .chain(JOB_SUFFIXES.iter().chain(&PAGES).map(|(_, route)| route))
        .chain([&HISTORY_SERIES, &ATTEMPT_LOG, &UNKNOWN]);
    routes.flat_map(|route| {
        STATUS_CLASSES
            .into_iter()
            .zip(&route.counts)
            .map(move |(class, counts)| ((route.label, class), counts))
    })
}

pub(crate) fn snapshot() -> Snapshot {
    route_counts()
        .filter_map(|(key, counts)| Some((key, counts.read()?)))
        .collect()
}

pub(crate) fn report() -> Option<Vec<HttpRouteCost>> {
    let mut rows: Vec<_> = route_counts()
        .filter_map(|((route, class), counts)| counts.row(route, class))
        .collect();
    rows.sort_unstable_by(|a, b| {
        (std::cmp::Reverse(a.cpu_us), &a.route, &a.status_class).cmp(&(
            std::cmp::Reverse(b.cpu_us),
            &b.route,
            &b.status_class,
        ))
    });
    (!rows.is_empty()).then_some(rows)
}

#[expect(unsafe_code, reason = "std does not expose the thread CPU clock")]
pub(crate) fn thread_cpu_ns() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes a timespec to the live, aligned pointer; the
    // clock is the calling thread's CPU clock, not the system's wall clock.
    let _result = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut time) };
    u64::try_from(time.tv_sec)
        .unwrap_or_default()
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::try_from(time.tv_nsec).unwrap_or_default())
}

fn micros(time: Duration) -> u64 {
    u64::try_from(time.as_micros()).unwrap_or(u64::MAX)
}

pub(crate) struct Measurement {
    started: Instant,
    cpu_ns: u64,
}

impl Measurement {
    pub(crate) fn start(started: Instant) -> Self {
        Self {
            started,
            cpu_ns: thread_cpu_ns(),
        }
    }

    /// Record response preparation before the socket write. Streams add their body bytes separately.
    pub(crate) fn finish(self, url: &str, status: u16, bytes: usize) -> StreamBytes {
        let cpu_ns = thread_cpu_ns().saturating_sub(self.cpu_ns);
        let wall_us = micros(self.started.elapsed());
        let counts = route(url).counts(status);
        counts.record(cpu_ns, wall_us, bytes as u64);
        StreamBytes(counts)
    }
}

pub(crate) fn record_replay(status: u16, cpu_ns: u64, elapsed: Duration, bytes: u64) {
    route(crate::replay_http::PATH)
        .counts(status)
        .record(cpu_ns, micros(elapsed), bytes);
}

pub(crate) struct StreamBytes(&'static Counts);

impl StreamBytes {
    pub(crate) fn add(&self, bytes: u64) {
        self.0.bytes.fetch_add(bytes, Relaxed);
    }
}

#[cfg(test)]
#[path = "tests/http_route_costs_tests.rs"]
mod tests;
#[cfg(test)]
pub(crate) use tests::ClientVersion as PreviousClientVersion;
