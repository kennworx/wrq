//! Sample Linux CPU counters without scanning procfs on status requests.
use crate::runner_usage::{Recorder, MINUTE};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    sync::{mpsc, Mutex},
    time::{Duration, Instant},
};

/// CPU time excluding child processes.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CpuTime {
    /// Observed CPU milliseconds since process start.
    pub cpu_millis: u64,
    /// Observed CPU milliseconds over approximately the last minute, once a baseline exists.
    pub minute_cpu_millis: Option<u64>,
}

/// Observed CPU time summed over threads with the same Linux name.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ThreadCpu {
    /// The kernel name, as in `/proc/self/task/<tid>/comm`.
    pub name: String,
    /// CPU observed in task samples; excludes work missed between samples.
    #[serde(flatten)]
    pub cpu: CpuTime,
}

/// Process total and sampled CPU time by thread name.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ThreadCpuReport {
    /// The process's CPU time, including threads that exited between samples.
    pub process: CpuTime,
    /// Sampled thread groups, in name order.
    pub threads: Vec<ThreadCpu>,
}

pub(crate) const INTERVAL: Duration = Duration::from_secs(5);
static REPORT: Mutex<Option<ThreadCpuReport>> = Mutex::new(None);

pub(crate) struct Sampling {
    record: Option<mpsc::Sender<Recorder>>,
    task: Option<std::thread::JoinHandle<()>>,
}

impl Sampling {
    pub(crate) fn record_usage(&self, recorder: Recorder) {
        if let Some(send) = &self.record {
            let _sent = send.send(recorder);
        }
    }
}

impl Drop for Sampling {
    fn drop(&mut self) {
        self.record.take();
        if let Some(task) = self.task.take() {
            let _finished = task.join();
        }
    }
}

/// Keep the guard for the life of the service; dropping it stops sampling.
pub(crate) fn start(interval: Duration) -> Option<Sampling> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let (record, receive) = mpsc::channel();
    let task = std::thread::Builder::new()
        .name("thread-cpu".into())
        .spawn(move || collect(&receive, interval))
        .ok()?;
    Some(Sampling {
        record: Some(record),
        task: Some(task),
    })
}

pub(crate) fn report() -> Option<ThreadCpuReport> {
    REPORT.lock().ok()?.clone()
}

fn collect(receive: &mpsc::Receiver<Recorder>, interval: Duration) {
    let mut history = History::default();
    let mut recorder = None;
    loop {
        let at = Instant::now();
        let sample = sample(&mut history, recorder.as_mut(), at, crate::service::now());
        if let Ok(mut report) = REPORT.lock() {
            *report = sample;
        }
        match receive.recv_timeout(interval.saturating_sub(at.elapsed())) {
            Ok(usage) => recorder = Some(usage),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if let Ok(mut report) = REPORT.lock() {
        *report = None;
    }
}

pub(crate) fn sample(
    history: &mut History,
    recorder: Option<&mut Recorder>,
    at: Instant,
    ts: u64,
) -> Option<ThreadCpuReport> {
    let ts = i64::try_from(ts).ok()?;
    let recorder = recorder.filter(|recorder| recorder.due(ts));
    let mut counts = BTreeMap::new();
    let readings: Vec<_> = fs::read_dir("/proc/self/task")
        .ok()?
        .filter_map(|entry| {
            let stat = fs::read(entry.ok()?.path().join("stat")).ok()?;
            let (task, name, ticks) = parse(&String::from_utf8_lossy(&stat))
                .map(|(task, name, ticks)| (task, name.to_owned(), ticks))?;
            if recorder.is_some() {
                *counts.entry(name.clone()).or_default() += 1;
            }
            Some((task, name, ticks))
        })
        .collect();
    let stat = fs::read_to_string("/proc/self/stat").ok()?;
    let (_, _, process) = parse(&stat)?;
    let report = history.record(at, process, readings);
    if let Some(recorder) = recorder {
        if let Err(error) = recorder.observe(at, ts, &report, &counts) {
            eprintln!("wrq: runner usage recording failed: {error:#}");
        }
    }
    Some(report)
}

// Include start time so a reused task ID does not inherit the old task's count.
type Task = (u32, u64);

pub(crate) fn parse(stat: &str) -> Option<(Task, &str, u64)> {
    let (tid, rest) = stat.split_once('(')?;
    let (name, rest) = rest.rsplit_once(')')?;
    let mut fields = rest.split_whitespace();
    // The name is the kernel's comm field. The remaining fields start at 3 (state).
    let user: u64 = fields.nth(11)?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    let born = fields.nth(6)?.parse().ok()?;
    Some(((tid.trim().parse().ok()?, born), name, user + system))
}

#[derive(Default)]
struct Totals {
    process: u64,
    threads: BTreeMap<String, u64>,
}

#[derive(Default)]
pub(crate) struct History {
    live: BTreeMap<Task, u64>,
    total: BTreeMap<String, u64>,
    snapshots: VecDeque<(Instant, Totals)>,
}

impl History {
    fn record(
        &mut self,
        at: Instant,
        process: u64,
        readings: impl IntoIterator<Item = (Task, String, u64)>,
    ) -> ThreadCpuReport {
        let previous = std::mem::take(&mut self.live);
        for (task, name, ticks) in readings {
            self.live.insert(task, ticks);
            *self.total.entry(name).or_default() +=
                ticks.saturating_sub(previous.get(&task).copied().unwrap_or(0));
        }
        while self
            .snapshots
            .get(1)
            .is_some_and(|(then, _)| at.duration_since(*then) >= MINUTE)
        {
            self.snapshots.pop_front();
        }
        let baseline = self
            .snapshots
            .front()
            .filter(|(then, _)| at.duration_since(*then) >= MINUTE)
            .map(|(_, totals)| totals);
        let report = ThreadCpuReport {
            process: cpu_time(process, baseline.map(|then| then.process)),
            threads: self
                .total
                .iter()
                .map(|(name, &ticks)| ThreadCpu {
                    name: name.clone(),
                    cpu: cpu_time(
                        ticks,
                        baseline.map(|then| then.threads.get(name).copied().unwrap_or(0)),
                    ),
                })
                .collect(),
        };
        self.snapshots.push_back((
            at,
            Totals {
                process,
                threads: self.total.clone(),
            },
        ));
        report
    }
}

fn cpu_time(ticks: u64, baseline: Option<u64>) -> CpuTime {
    let millis = |ticks| ticks * 1000 / crate::usage::TICKS_PER_SECOND;
    CpuTime {
        cpu_millis: millis(ticks),
        minute_cpu_millis: baseline.map(|then| millis(ticks.saturating_sub(then))),
    }
}

#[cfg(test)]
#[path = "tests/thread_cpu_tests.rs"]
mod tests;
