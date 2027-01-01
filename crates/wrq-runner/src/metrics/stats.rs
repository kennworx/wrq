//! What the running containers use, read from their cgroups without a child process and taken apart
//! from the polls that record exits and admit jobs: [`Runner::sample_stats`] runs on a
//! thread of its own and keeps the latest readings, and a poll only reads those. The readings feed
//! the job page (the graphs, the live numbers, the peak memory) and the memory quota watch.

mod outbox;
pub(crate) use outbox::SampleOutbox;
mod cgroups;
#[cfg(test)]
pub(crate) use cgroups::{parse_io_stat, SEARCH_AGAIN};
pub(crate) use cgroups::{Cgroups, Groups, Tree};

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
pub(crate) struct WrittenBytes(pub(crate) BTreeMap<String, ContainerWrites>);

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ContainerWrites {
    pub(crate) name: String,
    pub(crate) devices: BTreeMap<String, u64>,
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

/// Host cgroup v2 tree shared by usage sampling and kernel OOM observation.
pub(crate) fn cgroup_root() -> PathBuf {
    std::env::var_os("WRQ_CGROUP_ROOT").map_or_else(|| "/sys/fs/cgroup".into(), PathBuf::from)
}

/// One container's use: CPU in thousandths of one CPU, memory in bytes (what `docker stats` calls
/// usage: the cgroup's memory less its inactive file cache, which the kernel gives back at need).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reading {
    pub(crate) written: Option<BTreeMap<String, u64>>,
    pub(crate) cpu_millis: u64,
    pub(crate) cpu_sampled_at: Option<wrq_core::UnixMillis>,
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
    // The last fresh listing, or the first sample pass if no listing has succeeded.
    engine_poll_anchor: Mutex<Option<Instant>>,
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
    at: wrq_core::UnixMillis,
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
    launched: BTreeSet<String>,
    jobs: BTreeMap<String, WrittenBytes>,
    retired: BTreeSet<String>,
    finished: VecDeque<String>,
    sampling: bool,
}

impl Default for Sampled {
    /// The cgroup tree of this host, or the one `WRQ_CGROUP_ROOT` names.
    fn default() -> Self {
        Self::new(Box::new(Cgroups::new(cgroup_root())))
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
            engine_poll_anchor: Mutex::new(None),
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
        written.launched.remove(job);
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

    /// Resume sampling before Compose starts, even if a concurrent listing still sees no jobs.
    pub(crate) fn start(&self, job: &str) {
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        written.finished.retain(|id| id != job);
        written.launched.insert(job.to_owned());
    }

    fn expects_containers(&self) -> bool {
        if !self
            .written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .launched
            .is_empty()
        {
            return true;
        }
        // Polls also observe attempts recovered after a runner restart.
        self.poll_inventory
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .any(|entry| entry.observed.elapsed() <= crate::runner::POLL_INVENTORY_AGE)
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

    /// Take a per-CPU counter reading and return the online CPU count for host pressure.
    pub fn sample_cpu_load(&self, proc: &Path) -> Option<u32> {
        let stat = fs::read_to_string(proc.join("stat")).ok();
        self.sampled
            .cpu_load
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sample(stat.as_deref().unwrap_or_default());
        crate::cpu_pressure::online_cpus(stat.as_deref()?)
    }

    /// The latest live host CPU pressure, even when no jobs run.
    pub fn cpu_pressure(&self) -> Option<wrq_core::CpuPressure> {
        *self
            .sampled
            .host_pressure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Refresh live host PSI using the online CPU count from [`Self::sample_cpu_load`].
    pub fn sample_cpu_pressure(&self, proc: &Path, online_cpus: Option<u32>) {
        let reading = online_cpus
            .and_then(|cpus| crate::cpu_pressure::host(proc, cpus))
            .map(|(live, _)| live);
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
        self.engine_poll_stalled_at(limit, crate::clock::std_instant())
    }

    pub(crate) fn engine_poll_stalled_at(&self, limit: Duration, now: Instant) -> Option<Duration> {
        self.engine_poll_age(now)
            .filter(|age| !limit.is_zero() && *age >= limit)
    }

    /// Time until a stalled engine needs reporting, even if the sampler itself hangs.
    #[must_use]
    pub fn engine_stall_in(&self, limit: Duration, now: Instant) -> Duration {
        if limit.is_zero() {
            return Duration::MAX;
        }
        limit.saturating_sub(self.engine_poll_age(now).unwrap_or_default())
    }

    fn engine_poll_age(&self, now: Instant) -> Option<Duration> {
        self.sampled
            .engine_poll_anchor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .map(|anchor| now.saturating_duration_since(anchor))
    }

    /// Take the usage of this runner's running containers. A slow job cannot delay
    /// publication of another job's readings.
    /// Only a fresh empty listing with no known active attempts permits idle reconciliation.
    pub fn sample_stats(&self) {
        self.sampled
            .engine_poll_anchor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(crate::clock::std_instant);
        let trace = PassTrace::start();
        let started = Instant::now();
        let mut pass = self
            .sampled
            .sampling
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if pass.listing.can_wait(self.config.engine_stall_after)
            && !self.sampled.expects_containers()
        {
            // Don't attribute a long idle interval to the first job after it.
            pass.host_clock = crate::cpu_pressure::HostClock::default();
            trace.event(format_args!("idle; skipping inventory"));
            return;
        }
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
                *self
                    .sampled
                    .engine_poll_anchor
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(crate::clock::std_instant());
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
        let at = crate::clock::now_unix();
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
    let at = readings
        .iter()
        .filter_map(|(_, reading)| reading.cpu_sampled_at)
        .min()?;
    let (cpu_millis, memory) = usage(readings);
    Some(LiveReading {
        at_ms: at.as_millis(),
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
            Some(reading) if reading.cpu_sampled_at.is_some() => return None,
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
