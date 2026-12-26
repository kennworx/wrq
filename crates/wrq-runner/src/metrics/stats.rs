//! What the running containers use, read from their cgroups without a child process and taken apart
//! from the polls that record exits and admit jobs: [`Runner::sample_stats`] runs on a
//! thread of its own and keeps the latest readings, and a poll only reads those. The readings feed
//! the job page (the graphs, the live numbers, the peak memory) and the memory quota watch.

use crate::{
    docker::{self, Container},
    oom,
    runner::Runner,
    sample_pool::SamplePool,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

#[path = "sample_listing.rs"]
mod listing;
use listing::{InventoryState, Listing, PassTrace};

/// Enqueue a timing line without waiting for the runner's log sink.
pub fn log_sample_copy(detail: std::fmt::Arguments<'_>) {
    listing::log(format_args!("wrq: sample-publish {detail}"));
}

/// Retained high counters for each container and device, including containers no longer sampled.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct WrittenBytes(BTreeMap<String, ContainerWrites>);

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ContainerWrites {
    name: String,
    devices: BTreeMap<String, u64>,
}

impl WrittenBytes {
    pub(crate) fn observe(&mut self, id: &str, name: &str, devices: &BTreeMap<String, u64>) {
        let container = self.0.entry(id.to_owned()).or_default();
        name.clone_into(&mut container.name);
        for (device, bytes) in devices {
            let counter = container.devices.entry(device.clone()).or_default();
            *counter = (*counter).max(*bytes);
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn merge(&mut self, sample: &Self) {
        for (id, container) in &sample.0 {
            self.observe(id, &container.name, &container.devices);
        }
    }

    fn by_name(&self) -> BTreeMap<String, u64> {
        let mut totals = BTreeMap::<String, u64>::new();
        for container in self.0.values() {
            let total = totals.entry(container.name.clone()).or_default();
            *total = container
                .devices
                .values()
                .copied()
                .fold(*total, u64::saturating_add);
        }
        totals
    }

    pub(crate) fn total(&self) -> Option<u64> {
        (!self.0.is_empty()).then(|| {
            self.0
                .values()
                .flat_map(|container| container.devices.values())
                .copied()
                .fold(0, u64::saturating_add)
        })
    }
}

/// The newest ended jobs whose late samples are rejected.
const FINISHED_LIMIT: usize = 500;

/// Where the host's cgroup v2 tree is, unless `WRQ_CGROUP_ROOT` names another (the fake Docker's).
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// One container's use: CPU in thousandths of one CPU, memory in bytes (what `docker stats` calls
/// usage: the cgroup's memory less its inactive file cache, which the kernel gives back at need).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reading {
    pub(crate) written: Option<BTreeMap<String, u64>>,
    pub(crate) cpu_millis: u64,
    pub(crate) cpu_sampled_at_ms: Option<u64>,
    pub(crate) cpu_usage_usec: Option<u64>,
    pub(crate) cpu_throttled_usec: Option<u64>,
    pub(crate) cpu_pressure_usec: Option<u64>,
    /// The cgroup's `memory.peak` in bytes, when the kernel has it.
    pub(crate) memory_peak: Option<u64>,
    pub(crate) memory: u64,
    pub(crate) quota_memory: Option<u64>,
    pub(crate) clean_file: Option<u64>,
    pub(crate) split: Option<crate::ContainerMemory>,
}

/// What reads the use of containers, by their ids. A container it cannot read is no reading.
pub(crate) trait Sampler: Send + Sync {
    fn discover(&self, _ids: &[String], _groups: &mut Groups) {}

    fn read(&self, ids: &[String], tree: &mut Tree) -> Vec<(String, Reading)>;
}

/// Per-container cadence and the latest reading for a final sample.
#[derive(Default)]
struct SampleClock {
    count: u8,
    cpu_sum: u128,
    memory_sum: u128,
    cpu_max: u64,
    memory_max: u64,
    last: crate::WireSample,
    placement: Option<SamplePool>,
    host_intervals: Vec<crate::cpu_pressure::HostInterval>,
}

impl SampleClock {
    fn add(&mut self, sample: crate::WireSample, host: Option<crate::cpu_pressure::HostInterval>) {
        self.cpu_sum += u128::from(sample.cpu_usage);
        self.memory_sum += u128::from(sample.memory_usage);
        self.cpu_max = self.cpu_max.max(sample.cpu_usage);
        self.memory_max = self.memory_max.max(sample.memory_usage);
        let kept = self.last.usage_usec;
        self.last = sample;
        self.last.usage_usec = self.last.usage_usec.or(kept);
        self.count += 1;
        if let Some(next) = host {
            if let Some(last) = self
                .host_intervals
                .last_mut()
                .filter(|last| last.end_ms == next.start_ms)
            {
                last.append(next);
            } else {
                self.host_intervals.push(next);
            }
        }
    }

    fn sample(&self) -> crate::WireSample {
        let mut sample = self.last.clone();
        if self.count > 0 {
            let count = u64::from(self.count);
            sample.cpu_usage = u64::try_from(self.cpu_sum / u128::from(count)).unwrap_or(u64::MAX);
            sample.memory_usage =
                u64::try_from(self.memory_sum / u128::from(count)).unwrap_or(u64::MAX);
            sample.cpu_max = Some(self.cpu_max);
            sample.memory_max = Some(self.memory_max);
            sample.reading_count = Some(count);
            sample.interval_ms = Some(count * 1000);
        } else {
            // Preserve the final cumulative counter without counting the interval twice.
            sample.reading_count = Some(0);
            sample.interval_ms = Some(0);
        }
        sample.host_cpu_pressure = self
            .host_intervals
            .iter()
            .filter_map(|interval| interval.segment())
            .collect();
        sample
    }

    fn reset(&mut self) {
        self.count = 0;
        self.cpu_sum = 0;
        self.memory_sum = 0;
        self.cpu_max = 0;
        self.memory_max = 0;
        self.host_intervals.clear();
    }
}

/// The most samples one attempt keeps for the coordinator, the oldest dropped first: hours of one
/// container's, while a coordinator collects them every few seconds.
const OUTBOX_CAP: usize = 2048;

fn push(
    outbox: &mut HashMap<String, Vec<crate::WireSample>>,
    job: &str,
    sample: crate::WireSample,
) {
    let waiting = outbox.entry(job.to_owned()).or_default();
    if waiting.len() >= OUTBOX_CAP {
        waiting.remove(0);
    }
    waiting.push(sample);
}

/// Samples waiting for the coordinator to take them with its next observation of their attempt.
#[derive(Default)]
pub(crate) struct SampleOutbox {
    clocks: Mutex<HashMap<String, SampleClock>>,
    outbox: Mutex<HashMap<String, Vec<crate::WireSample>>>,
    dropped: Mutex<u64>,
}

impl SampleOutbox {
    pub(crate) fn record(
        &self,
        container: &docker::RunningJob,
        reading: &Reading,
        ts_ms: u64,
        host: Option<crate::cpu_pressure::HostInterval>,
        placement: Option<SamplePool>,
    ) {
        let mut clocks = self.clocks.lock().unwrap_or_else(PoisonError::into_inner);
        let clock = clocks.entry(container.id.clone()).or_default();
        // A CPU reading is a delta from the preceding cgroup read. Endpoint placement
        // alone is insufficient, even if the entire move fell between two sampler passes.
        let pool = placement.filter(|pool| {
            clock.placement == Some(*pool)
                || (clock.last.container_id.is_empty() && matches!(pool, SamplePool::Launch(_)))
        });
        clock.placement = placement;
        let sample = crate::WireSample {
            container_id: container.id.clone(),
            job_id: container.job.clone(),
            service: container.service.clone(),
            kind: container.kind.clone(),
            pool: pool.map(|pool| pool.name().to_owned()),
            ts_ms,
            cpu_usage: reading.cpu_millis,
            memory_usage: reading.memory,
            usage_usec: reading.cpu_usage_usec,
            throttled_usec: reading.cpu_throttled_usec,
            cpu_pressure_usec: reading.cpu_pressure_usec,
            host_cpu_pressure: Vec::new(),
            memory_peak: reading.memory_peak,
            cpu_max: None,
            memory_max: None,
            reading_count: None,
            interval_ms: None,
            final_sample: false,
        };
        if clock.count > 0 && clock.last.pool != sample.pool {
            self.flush(clock);
        }
        clock.add(sample, host);
        if clock.count == 10 {
            self.flush(clock);
        }
    }

    fn flush(&self, clock: &mut SampleClock) {
        let sample = clock.sample();
        clock.last = sample.clone();
        clock.reset();
        if sample.job_id.is_empty() {
            *self.dropped.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        } else {
            let job = sample.job_id.clone();
            let mut outbox = self.outbox.lock().unwrap_or_else(PoisonError::into_inner);
            push(&mut outbox, &job, sample);
        }
    }

    /// Mark containers absent from a successful running listing as finished.
    pub(crate) fn finish_missing(&self, running: &[docker::RunningJob]) {
        let mut clocks = self.clocks.lock().unwrap_or_else(PoisonError::into_inner);
        let ended: Vec<_> = clocks
            .keys()
            .filter(|id| !running.iter().any(|job| &job.id == *id))
            .cloned()
            .collect();
        let mut outbox = self.outbox.lock().unwrap_or_else(PoisonError::into_inner);
        for id in ended {
            if let Some(clock) = clocks.remove(&id) {
                let mut sample = clock.sample();
                sample.final_sample = true;
                if !sample.job_id.is_empty() {
                    let job = sample.job_id.clone();
                    push(&mut outbox, &job, sample);
                }
            }
        }
    }

    pub(crate) fn finish_job(&self, job: &str) {
        let mut clocks = self.clocks.lock().unwrap_or_else(PoisonError::into_inner);
        let ended: Vec<_> = clocks
            .iter()
            .filter(|(_, clock)| clock.last.job_id == job)
            .map(|(id, _)| id.clone())
            .collect();
        let mut outbox = self.outbox.lock().unwrap_or_else(PoisonError::into_inner);
        for id in ended {
            if let Some(clock) = clocks.remove(&id) {
                let mut sample = clock.sample();
                sample.final_sample = true;
                push(&mut outbox, job, sample);
            }
        }
    }

    /// Takes the samples of attempt `job` waiting for the coordinator.
    pub(crate) fn drain(&self, job: &str) -> Vec<crate::WireSample> {
        self.outbox
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(job)
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn dropped(&self) -> u64 {
        *self.dropped.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The readings of [`Runner::sample_stats`] kept for the polls, and what takes them.
pub(crate) struct Sampled {
    kept: Mutex<Kept>,
    sampling: Mutex<Sampling>,
    host_pressure: Mutex<Option<wrq_core::CpuPressure>>,
    cpu_load: Mutex<crate::cpu_load::CpuLoadHistory>,
    written: Mutex<WrittenState>,
    pub(crate) samples: SampleOutbox,
    pub(crate) sample_pools: Arc<crate::sample_pool::SamplePools>,
    pub(crate) pool_epoch: std::sync::atomic::AtomicU64,
    pub(crate) poll_inventory: Mutex<BTreeMap<String, crate::runner::PollInventory>>,
    engine_poll_started_ms: std::sync::atomic::AtomicU64,
    engine_poll_ok_ms: std::sync::atomic::AtomicU64,
    sampler: Arc<dyn Sampler>,
}

type Readings = Vec<(String, Reading)>;

struct Sampling {
    listing: Listing,
    host_clock: crate::cpu_pressure::HostClock,
    groups: Groups,
    trees: HashMap<String, Tree>,
    in_flight: BTreeSet<String>,
    send: mpsc::Sender<FinishedRead>,
    receive: mpsc::Receiver<FinishedRead>,
}

struct FinishedRead {
    job: String,
    ids: Vec<String>,
    tree: Tree,
    readings: Readings,
    placement: Option<SamplePool>,
    at: u64,
    host: Option<crate::cpu_pressure::HostInterval>,
}

impl Default for Sampling {
    fn default() -> Self {
        let (send, receive) = mpsc::channel();
        Self {
            listing: Listing::default(),
            host_clock: crate::cpu_pressure::HostClock::default(),
            groups: Groups::default(),
            trees: HashMap::new(),
            in_flight: BTreeSet::new(),
            send,
            receive,
        }
    }
}

#[derive(Default)]
struct Kept {
    jobs: HashMap<String, JobReading>,
    listed: Option<bool>,
}

#[derive(Default)]
struct JobReading {
    readings: Readings,
    live: Option<LiveReading>,
    failure: Option<&'static str>,
}

impl Kept {
    fn sample(&self, job: &str, ids: &[String]) -> (Readings, Option<&'static str>) {
        let kept = self.jobs.get(job);
        let readings = kept
            .into_iter()
            .flat_map(|entry| &entry.readings)
            .filter(|(id, _)| ids.contains(id))
            .cloned()
            .collect();
        let failure = match (self.listed, kept) {
            (_, Some(entry)) => entry.failure,
            (Some(false), None) => Some("container listing failed"),
            (_, None) => Some("not sampled yet"),
        };
        (
            readings,
            failure.or_else(|| {
                kept.filter(|entry| entry.readings.is_empty())
                    .map(|_| "not sampled yet")
            }),
        )
    }
}

#[derive(Default)]
struct WrittenState {
    jobs: BTreeMap<String, WrittenBytes>,
    retired: BTreeSet<String>,
    finished: VecDeque<String>,
    sampling: bool,
}

impl Default for Sampled {
    /// The cgroup tree of this host, or the one `WRQ_CGROUP_ROOT` names.
    fn default() -> Self {
        let root =
            std::env::var_os("WRQ_CGROUP_ROOT").map_or_else(|| CGROUP_ROOT.into(), PathBuf::from);
        Self::new(Box::new(Cgroups::new(root)))
    }
}

impl Sampled {
    pub(crate) fn new(sampler: Box<dyn Sampler>) -> Self {
        Self {
            kept: Mutex::default(),
            sampling: Mutex::default(),
            host_pressure: Mutex::default(),
            cpu_load: Mutex::default(),
            written: Mutex::default(),
            samples: SampleOutbox::default(),
            sample_pools: Arc::default(),
            pool_epoch: std::sync::atomic::AtomicU64::default(),
            poll_inventory: Mutex::default(),
            engine_poll_started_ms: std::sync::atomic::AtomicU64::default(),
            engine_poll_ok_ms: std::sync::atomic::AtomicU64::default(),
            sampler: sampler.into(),
        }
    }

    #[cfg(test)]
    pub(crate) fn sample_jobs(&self, jobs: &[docker::RunningJob]) {
        self.begin_sample();
        let ids: Vec<String> = jobs.iter().map(|job| job.id.clone()).collect();
        let mut groups = Groups::default();
        self.sampler.discover(&ids, &mut groups);
        let mut tree = Tree::default();
        tree.prepare(&ids, &groups);
        let readings = self.sampler.read(&ids, &mut tree);
        self.record_jobs(jobs, &readings);
    }

    pub(crate) fn begin_sample(&self) {
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        written.sampling = true;
        written.retired.clear();
    }

    pub(crate) fn record_jobs(&self, jobs: &[docker::RunningJob], readings: &[(String, Reading)]) {
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        for (id, reading) in readings {
            if let Some(devices) = &reading.written {
                if let Some(container) =
                    jobs.iter().find(|job| job.id == *id && !job.job.is_empty())
                {
                    let job = &container.job;
                    if !written.retired.contains(job) && !written.finished.contains(job) {
                        written.jobs.entry(job.clone()).or_default().observe(
                            id,
                            &container.name,
                            devices,
                        );
                    }
                }
            }
        }
        written.sampling = false;
        written.retired.clear();
    }

    pub(crate) fn set_pool(&self, job: &str, pool: Option<SamplePool>) {
        let mut pools = self
            .sample_pools
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        pools.insert(job.to_owned(), pool);
    }

    /// Take the last total once and reject late readings of this attempt.
    pub(crate) fn finish(&self, job: &str) -> Option<u64> {
        self.sample_pools
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(job);
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        if written.sampling {
            written.retired.insert(job.to_owned());
        }
        written.finished.retain(|id| id != job);
        written.finished.push_back(job.to_owned());
        if written.finished.len() > FINISHED_LIMIT {
            written.finished.pop_front();
        }
        written.jobs.remove(job).and_then(|value| value.total())
    }

    /// Allow a new attempt with the same job id to be sampled.
    pub(crate) fn start(&self, job: &str) {
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .finished
            .retain(|id| id != job);
    }

    /// Retain high counters across recovery before grouping by name. The job total only uses
    /// this runner's counters. Read without consuming so a failed save can be retried.
    pub(crate) fn update_writes(&self, attempt: &mut crate::Attempt) -> Option<u64> {
        let written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        let reading = written.jobs.get(&attempt.id);
        if let Some(reading) = reading {
            attempt.write_counters.merge(reading);
            attempt.usage.container_written_bytes = attempt.write_counters.by_name();
        }
        attempt.usage.written_bytes = reading.and_then(WrittenBytes::total);
        attempt.usage.written_bytes
    }

    #[cfg(test)]
    pub(crate) fn written_total(&self, job: &str) -> Option<u64> {
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .jobs
            .get(job)
            .and_then(WrittenBytes::total)
    }
}

impl Runner {
    /// Takes the samples of attempt `id` waiting for the coordinator, once: only what answers the
    /// coordinator calls it, so the runner's own polls lose none.
    pub fn take_samples(&self, id: &str) -> Vec<crate::WireSample> {
        self.sampled.samples.drain(id)
    }

    /// Known rolling busy percentages for each CPU, even when no jobs run.
    pub fn cpu_loads(&self) -> wrq_core::CpuLoads {
        self.cpu_load_sample().0
    }

    /// Rolling load and the monotonic end of its sampling window, read together.
    pub fn cpu_load_sample(&self) -> (wrq_core::CpuLoads, Option<std::time::Instant>) {
        let history = self
            .sampled
            .cpu_load
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        (
            history.read(crate::clock::std_instant()),
            history.window_end(),
        )
    }

    /// Take a per-CPU counter reading from Linux procfs.
    pub fn sample_cpu_load(&self, proc: &std::path::Path) {
        let text = fs::read_to_string(proc.join("stat")).unwrap_or_default();
        self.sampled
            .cpu_load
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sample(&text);
    }

    /// The latest live host CPU pressure, even when no jobs run.
    pub fn cpu_pressure(&self) -> Option<wrq_core::CpuPressure> {
        *self
            .sampled
            .host_pressure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Refresh live host PSI from procfs without waiting for Docker.
    pub fn sample_cpu_pressure(&self, proc: &std::path::Path) {
        let reading = crate::cpu_pressure::host(proc).map(|(live, _)| live);
        *self
            .sampled
            .host_pressure
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = reading;
    }

    /// How long container-engine polling has gone without a fresh listing once sampling
    /// has started. Returns `None` while polling is fresh, when `limit` is zero, or before
    /// the first sample pass.
    #[must_use]
    pub fn engine_poll_stalled(&self, limit: Duration) -> Option<Duration> {
        self.engine_poll_stalled_at(limit, crate::runner::now())
    }

    pub(crate) fn engine_poll_stalled_at(&self, limit: Duration, now_ms: u64) -> Option<Duration> {
        let limit_ms = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX);
        if limit_ms == 0 {
            return None;
        }
        let started = self
            .sampled
            .engine_poll_started_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        if started == 0 {
            return None;
        }
        let last_ok = self
            .sampled
            .engine_poll_ok_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        let anchor = if last_ok != 0 { last_ok } else { started };
        let elapsed_ms = now_ms.saturating_sub(anchor);
        (elapsed_ms >= limit_ms).then(|| Duration::from_millis(elapsed_ms))
    }

    /// Take the usage of this runner's running containers. A slow job cannot delay
    /// publication of another job's readings.
    pub fn sample_stats(&self) {
        let _ = self.sampled.engine_poll_started_ms.compare_exchange(
            0,
            crate::runner::now(),
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        );
        let trace = PassTrace::start();
        let started = Instant::now();
        let mut pass = self
            .sampled
            .sampling
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Sampling {
            listing,
            groups,
            host_clock,
            ..
        } = &mut *pass;
        let (listed, state) = listing.refresh(
            &self.instance,
            &self.sampled.sampler,
            groups,
            host_clock,
            trace,
        );
        self.sample_listed(&mut pass, &listed, state, trace);
        trace.event(format_args!(
            "end elapsed_ms={}",
            started.elapsed().as_millis()
        ));
    }

    fn sample_listed(
        &self,
        pass: &mut Sampling,
        listed: &[docker::RunningJob],
        state: InventoryState,
        trace: PassTrace,
    ) {
        let mut jobs = BTreeMap::<String, Vec<_>>::new();
        for container in listed {
            jobs.entry(container.job.clone())
                .or_default()
                .push(container);
        }
        pass.trees.retain(|job, _| jobs.contains_key(job));
        self.sampled.begin_sample();
        let host = match state {
            InventoryState::Fresh(host) => {
                self.sampled
                    .engine_poll_ok_ms
                    .store(crate::runner::now(), std::sync::atomic::Ordering::Relaxed);
                self.keep_listing(&jobs);
                self.sampled.samples.finish_missing(listed);
                host
            }
            InventoryState::Waiting => None,
            InventoryState::Failed => {
                self.sampled
                    .kept
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .listed = Some(false);
                None
            }
        };
        let at = crate::runner::now();
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut waiting = BTreeSet::new();
        let mut started = BTreeSet::new();
        for (job, containers) in &jobs {
            waiting.insert(job.clone());
            if pass.in_flight.insert(job.clone()) {
                started.insert(job.clone());
                let ids = containers
                    .iter()
                    .map(|container| container.id.clone())
                    .collect::<Vec<_>>();
                let mut tree = pass.trees.remove(job).unwrap_or_default();
                tree.prepare(&ids, &pass.groups);
                self.read_job(
                    &pass.send,
                    trace,
                    FinishedRead {
                        job: job.clone(),
                        ids,
                        tree,
                        readings: Vec::new(),
                        placement: None,
                        at,
                        host,
                    },
                );
            } else {
                trace.event(format_args!("read job={job} still pending"));
                self.keep_job(job.clone(), Err("sampler busy"));
            }
        }
        let mut readings = Vec::new();
        while !waiting.is_empty() {
            let Ok(result) = pass
                .receive
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            else {
                break;
            };
            waiting.remove(&result.job);
            pass.in_flight.remove(&result.job);
            if let Some(containers) = jobs.get(&result.job) {
                readings.extend(self.publish_read(pass, result, containers));
            }
        }
        for job in waiting.intersection(&started) {
            trace.event(format_args!("read job={job} pending at deadline"));
            self.keep_job(job.clone(), Err("read timed out"));
        }
        self.sampled.record_jobs(listed, &readings);
    }

    fn read_job(
        &self,
        send: &mpsc::Sender<FinishedRead>,
        trace: PassTrace,
        mut result: FinishedRead,
    ) {
        let dir = self.directory(&result.job);
        let send = send.clone();
        let sampler = Arc::clone(&self.sampled.sampler);
        let pools = Arc::clone(&self.sampled.sample_pools);
        crate::spawn_named("sample-job", move || {
            let started = Instant::now();
            trace.event(format_args!("read job={} start", result.job));
            let pool = || crate::sample_pool::sample_pool(&dir, &pools, &result.job);
            let before = pool();
            result.readings = sampler.read(&result.ids, &mut result.tree);
            result.placement = before.filter(|before| pool() == Some(*before));
            trace.event(format_args!(
                "read job={} end elapsed_ms={}",
                result.job,
                started.elapsed().as_millis()
            ));
            // The pass may have ended, but its receiver stays for the next one.
            drop(send.send(result));
        });
    }

    fn publish_read(
        &self,
        pass: &mut Sampling,
        mut result: FinishedRead,
        containers: &[&docker::RunningJob],
    ) -> Readings {
        pass.trees.insert(result.job.clone(), result.tree);
        result
            .ids
            .retain(|id| containers.iter().any(|c| &c.id == id));
        result.readings.retain(|(id, _)| result.ids.contains(id));
        if result.ids.is_empty() {
            return Vec::new(); // The job ID may now name a new attempt.
        }
        pass.groups.forget_unread(&result.ids, &result.readings);
        for container in containers {
            if let Some((_, reading)) = result.readings.iter().find(|(id, _)| *id == container.id) {
                self.sampled.samples.record(
                    container,
                    reading,
                    result.at,
                    result.host,
                    result.placement,
                );
            }
        }
        let readings = result.readings.clone();
        let missing = missing_cpu_reason(
            containers.iter().map(|c| (c.id.as_str(), c.name.as_str())),
            &readings,
        );
        let live = live_rate(&readings, missing.as_deref());
        self.keep_job(result.job, Ok((result.readings, live, missing)));
        readings
    }

    fn keep_listing(&self, jobs: &BTreeMap<String, Vec<&docker::RunningJob>>) {
        const GONE: &str = "container gone from sampler listing";
        let inventory = self
            .sampled
            .poll_inventory
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut kept = self
            .sampled
            .kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        kept.listed = Some(true);
        kept.jobs.retain(|job, entry| {
            if jobs.contains_key(job) {
                if entry.failure == Some(GONE) {
                    *entry = JobReading::default();
                }
                return true;
            }
            let was_listed = entry.failure != Some(GONE);
            entry.failure = Some(GONE);
            was_listed || inventory.contains_key(job)
        });
    }

    fn keep_job(
        &self,
        job: String,
        reading: Result<(Readings, Option<LiveReading>, Option<String>), &'static str>,
    ) {
        let mut kept = self
            .sampled
            .kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = kept.jobs.entry(job).or_default();
        match reading {
            Ok((readings, live, missing)) if !readings.is_empty() => {
                entry.readings = readings;
                entry.failure = None;
                if let Some(live) = live {
                    entry.live = Some(live);
                } else if let Some(last) = &mut entry.live {
                    last.reason = missing;
                }
            }
            Ok(_) => entry.failure = Some("container cgroup unreadable"),
            Err(reason) => entry.failure = Some(reason),
        }
    }

    /// Latest CPU measurement for this exact attempt ID, read without Docker or state files.
    pub fn live_reading(&self, attempt_id: &str) -> Option<LiveReading> {
        let kept = self
            .sampled
            .kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let job = kept.jobs.get(attempt_id)?;
        let mut reading = job.live.clone()?;
        if let Some(failure) = job.failure {
            reading.reason = Some(failure.to_owned());
        }
        Some(reading)
    }

    pub(crate) fn sampled_job(
        &self,
        job: &str,
        ids: &[String],
    ) -> (Readings, Option<&'static str>) {
        self.sampled
            .kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sample(job, ids)
    }
}

/// In-memory sampler data for a read-only live job view.
#[derive(Clone)]
pub struct LiveReading {
    /// Unix milliseconds of the oldest measured rate included in this reading.
    pub at_ms: u64,
    /// Measured CPU use in thousandths of one CPU.
    pub cpu_millis: u64,
    /// Sampled memory use in bytes.
    pub memory: u64,
    /// Whether a listed container did not supply a CPU rate.
    pub partial: bool,
    /// Why a rate is missing, or why the last reading was retained.
    pub reason: Option<String>,
}

fn live_rate(readings: &Readings, reason: Option<&str>) -> Option<LiveReading> {
    let at_ms = readings
        .iter()
        .filter_map(|(_, reading)| reading.cpu_sampled_at_ms)
        .min()?;
    let (cpu_millis, memory) = usage(readings);
    Some(LiveReading {
        at_ms,
        cpu_millis,
        memory,
        partial: reason.is_some(),
        reason: reason.map(str::to_owned),
    })
}

pub(crate) fn missing_cpu_reason<'a>(
    mut containers: impl Iterator<Item = (&'a str, &'a str)>,
    answers: &[(String, Reading)],
) -> Option<String> {
    containers.find_map(|(id, name)| {
        let reading = answers
            .iter()
            .find(|(key, _)| key == id)
            .map(|(_, reading)| reading);
        let reason = match reading {
            Some(reading) if reading.cpu_sampled_at_ms.is_some() => return None,
            Some(reading) if reading.cpu_usage_usec.is_some() => {
                "waiting for a second counter reading"
            }
            Some(_) => "CPU counter unavailable",
            None => "cgroup unreadable or gone",
        };
        Some(format!(
            "container {} has no CPU rate: {reason}",
            name.trim_start_matches('/')
        ))
    })
}

/// Reads containers from a cgroup v2 tree: `memory.current`, `memory.stat` and `cpu.stat` in the
/// group of each. CPU is the cumulative `usage_usec` over the time since the last reading, so a
/// container's first reading has none.
pub(crate) struct Cgroups {
    root: PathBuf,
    #[cfg(test)]
    state: Mutex<(Groups, Tree)>,
}

/// Retry missing paths at this cadence; newly listed containers are looked for at once.
pub(crate) const SEARCH_AGAIN: Duration = Duration::from_secs(5);

/// Shared cgroup discovery. The sampler searches for all missing paths on one walk.
#[derive(Clone, Default)]
pub(crate) struct Groups {
    paths: BTreeMap<String, PathBuf>,
    searched: BTreeSet<String>,
    walked_at: Option<Instant>,
}

impl Groups {
    fn locate(&mut self, root: &Path, ids: &[String], now: Instant) {
        self.paths.retain(|id, _| ids.contains(id));
        self.searched.retain(|id| ids.contains(id));
        let lost: BTreeSet<String> = ids
            .iter()
            .filter(|id| !self.paths.contains_key(*id))
            .cloned()
            .collect();
        let new = lost.iter().any(|id| !self.searched.contains(id));
        let due = self
            .walked_at
            .is_none_or(|at| now.saturating_duration_since(at) >= SEARCH_AGAIN);
        if !lost.is_empty() && (new || due) {
            self.walked_at = Some(now);
            let found = oom::locate(root, &lost);
            self.searched = lost;
            self.paths.extend(found);
        }
    }

    fn forget_unread(&mut self, ids: &[String], readings: &Readings) {
        for id in ids {
            if !readings.iter().any(|(read, _)| read == id) && self.paths.remove(id).is_some() {
                self.searched.insert(id.clone());
            }
        }
    }
}

/// Each in-flight job owns its CPU baselines; a read never holds the shared discovery state.
#[derive(Default)]
pub(crate) struct Tree {
    seen: BTreeMap<String, Seen>,
}

impl Tree {
    fn prepare(&mut self, ids: &[String], groups: &Groups) {
        self.seen
            .retain(|id, seen| ids.contains(id) && groups.paths.get(id) == Some(&seen.group));
        for id in ids {
            if let Some(group) = groups.paths.get(id) {
                self.seen.entry(id.clone()).or_insert_with(|| Seen {
                    group: group.clone(),
                    cpu: None,
                });
            }
        }
    }

    fn read(&mut self, now: Instant) -> Readings {
        let mut readings = Vec::new();
        self.seen.retain(|id, group| {
            if let Some(reading) = group.read(now) {
                readings.push((id.clone(), reading));
                true
            } else {
                false
            }
        });
        readings
    }
}

/// A container's group, found once, and its CPU time at the last reading.
struct Seen {
    group: PathBuf,
    cpu: Option<(u64, Instant)>,
}

impl Cgroups {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root,
            #[cfg(test)]
            state: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn read_at(&self, ids: &[String], now: Instant) -> Readings {
        let (groups, tree) = &mut *self.state.lock().unwrap_or_else(PoisonError::into_inner);
        groups.locate(&self.root, ids, now);
        tree.prepare(ids, groups);
        let readings = tree.read(now);
        groups.forget_unread(ids, &readings);
        readings
    }
}

impl Sampler for Cgroups {
    fn discover(&self, ids: &[String], groups: &mut Groups) {
        groups.locate(&self.root, ids, crate::clock::std_instant());
    }

    fn read(&self, _: &[String], tree: &mut Tree) -> Readings {
        tree.read(crate::clock::std_instant())
    }
}

impl Seen {
    fn read(&mut self, now: Instant) -> Option<Reading> {
        let current = number(&self.group.join("memory.current"))?;
        let stat = fs::read_to_string(self.group.join("memory.stat")).ok();
        let value = |name| stat.as_deref().and_then(|text| stat_field(text, name));
        let inactive = value("inactive_file").unwrap_or(0);
        let split = (|| {
            Some(crate::ContainerMemory {
                anon_mib: value("anon")? >> 20,
                file_mib: value("file")? >> 20,
                active_file_mib: value("active_file")? >> 20,
                current_mib: current >> 20,
                container_name: None,
            })
        })();
        // `kernel` includes kernel_stack, pagetables and slab; subtract its reclaimable
        // slab to avoid counting it. Shmem is file-backed but not clean file cache.
        // Dirty and writeback pages cannot be reclaimed until written. Missing fields
        // make the quota watch fall back to the displayed memory instead of zero.
        let quota_memory = (|| {
            Some(
                value("anon")?
                    .saturating_add(value("shmem")?)
                    .saturating_add(value("kernel")?.saturating_sub(value("slab_reclaimable")?))
                    .saturating_add(value("file_dirty")?)
                    .saturating_add(value("file_writeback")?),
            )
        })();
        let clean_file = (|| {
            Some(
                value("file")?
                    .saturating_sub(value("shmem")?)
                    .saturating_sub(value("file_dirty")?)
                    .saturating_sub(value("file_writeback")?),
            )
        })();
        let cpu_stat = fs::read_to_string(self.group.join("cpu.stat")).ok();
        let cpu_field = |key: &str| {
            cpu_stat.as_deref().and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix(key)?.trim().parse::<u64>().ok())
            })
        };
        let usec = cpu_field("usage_usec ");
        let before = std::mem::replace(&mut self.cpu, usec.map(|usec| (usec, now)));
        let delta = before.zip(usec);
        let cpu_millis = delta.map_or(0, |((was, at), usec)| {
            let micros =
                u64::try_from(now.saturating_duration_since(at).as_micros()).unwrap_or(u64::MAX);
            usec.saturating_sub(was)
                .saturating_mul(1000)
                .checked_div(micros)
                .unwrap_or(0)
        });
        let written = fs::read_to_string(self.group.join("io.stat"))
            .ok()
            .and_then(|text| parse_io_stat(&text));
        Some(Reading {
            written,
            cpu_millis,
            cpu_sampled_at_ms: delta.map(|_| crate::runner::now()),
            cpu_usage_usec: usec,
            cpu_throttled_usec: cpu_field("throttled_usec "),
            cpu_pressure_usec: fs::read_to_string(self.group.join("cpu.pressure"))
                .ok()
                .and_then(|text| crate::cpu_pressure::some_field(&text, "total")),
            memory_peak: number(&self.group.join("memory.peak")),
            memory: current.saturating_sub(inactive),
            quota_memory,
            clean_file,
            split,
        })
    }
}

/// Device write counters; an empty file is a valid empty reading, malformed records are unknown.
pub(crate) fn parse_io_stat(text: &str) -> Option<BTreeMap<String, u64>> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let mut words = line.split_whitespace();
            let device = words.next()?;
            let (major, minor) = device.split_once(':')?;
            major.parse::<u32>().ok()?;
            minor.parse::<u32>().ok()?;
            let value = words
                .find_map(|word| word.strip_prefix("wbytes="))?
                .parse::<u64>()
                .ok()?;
            Some((device.to_owned(), value))
        })
        .collect()
}

/// The one number a cgroup file holds.
fn number(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn stat_field(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once(' ')?;
        (key == name).then(|| value.trim().parse().ok())?
    })
}

/// CPU (thousandths of a CPU) and memory bytes summed over the readings.
pub(crate) fn usage(readings: &[(String, Reading)]) -> (u64, u64) {
    readings.iter().fold((0, 0), |(cpu, memory), (_, reading)| {
        (cpu + reading.cpu_millis, memory + reading.memory)
    })
}

/// Complete readings keyed by service, or by container name for Forgejo CI jobs.
pub(crate) fn container_memory(
    readings: &[(String, Reading)],
    containers: &[Container],
    forgejo: bool,
) -> BTreeMap<String, crate::ContainerMemory> {
    readings
        .iter()
        .filter_map(|(id, reading)| {
            let container = containers.iter().find(|container| container.id == *id)?;
            let runtime_name = container.name.trim_start_matches('/');
            let name = if forgejo {
                runtime_name
            } else {
                container
                    .config
                    .labels
                    .get("com.docker.compose.service")
                    .map_or(runtime_name, String::as_str)
            };
            let mut memory = reading.split.clone()?;
            memory.container_name =
                (!runtime_name.is_empty() && runtime_name != name).then(|| runtime_name.to_owned());
            (!name.is_empty()).then_some((name.to_owned(), memory))
        })
        .collect()
}

/// Anonymous, file and current memory from one complete cgroup reading.
pub(crate) fn memory_split(memory: &crate::ContainerMemory) -> String {
    let words = wrq_core::MemoryCap::words;
    format!(
        "anon {}, file {}, current {}",
        words(memory.anon_mib),
        words(memory.file_mib),
        words(memory.current_mib)
    )
}

/// Why a job's containers, taken together, passed its memory `quota` (bytes): the quota and the
/// service holding the most, as the page says it. `None` when they hold no more than the quota, or
/// when no container answered.
pub(crate) fn quota_breach(
    answers: &[(String, Reading)],
    containers: &[Container],
    quota: u64,
    forgejo: bool,
) -> Option<String> {
    let held: Vec<(&str, u64)> = answers
        .iter()
        .map(|(id, reading)| {
            let name = containers
                .iter()
                .find(|container| container.id == *id)
                .and_then(|container| {
                    if forgejo {
                        let name = container.name.trim_start_matches('/');
                        (!name.is_empty()).then_some(name)
                    } else {
                        container
                            .config
                            .labels
                            .get("com.docker.compose.service")
                            .map(String::as_str)
                    }
                });
            (
                name.unwrap_or(id),
                reading.quota_memory.unwrap_or(reading.memory),
            )
        })
        .collect();
    let total = held.iter().map(|(_, bytes)| bytes).sum::<u64>();
    if total <= quota {
        return None;
    }
    let (service, bytes) =
        held.iter()
            .copied()
            .reduce(|most, next| if next.1 > most.1 { next } else { most })?;
    let words = |bytes: u64| wrq_core::MemoryCap::words(bytes >> 20);
    let cache = answers
        .iter()
        .map(|(_, reading)| reading.quota_memory.and(reading.clean_file))
        .sum::<Option<u64>>();
    let counted = if answers
        .iter()
        .all(|(_, reading)| reading.quota_memory.is_some())
    {
        format!(
            "{} counted (anon, shmem, kernel and dirty/writeback)",
            words(total)
        )
    } else {
        format!("{} counted (includes fallback usage)", words(total))
    };
    let cache = cache.map_or_else(
        || "file cache unavailable".to_owned(),
        |cache| format!("{} file cache not counted", words(cache)),
    );
    let all = held
        .iter()
        .zip(answers)
        .map(|((name, bytes), (_, reading))| {
            let split = reading
                .split
                .as_ref()
                .map_or_else(|| "split unavailable".to_owned(), memory_split);
            format!("`{name}` {} ({split})", words(*bytes))
        })
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "the job passed its memory quota of {} ({counted}; {cache}; largest: `{service}`, {}; containers: {all})",

        words(quota),
        words(bytes)
    ))
}
