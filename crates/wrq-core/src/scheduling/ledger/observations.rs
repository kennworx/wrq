//! Host observations, config reloads, and queue state reads.
//! Retains admitted quotas while refreshing transient resource facts.

use super::{
    Admission, CpuProfileObservation, DiskSpace, HostConfig, JobId, Ledger, QueueHold, Waiting,
};
use crate::UnixMillis;
use std::time::Duration;

impl Ledger {
    /// Set the current counted CPU use in thousandths for a job.
    pub fn observe_counted_cpu(&mut self, id: &JobId, milli_cpus: u64) {
        self.counted_cpu.insert(id.clone(), milli_cpus);
    }

    /// Replace a job's profile, elapsed time and live peak for pool admission.
    pub fn observe_cpu_profile(
        &mut self,
        id: &JobId,
        profile: Option<Vec<Option<u64>>>,
        elapsed_secs: u64,
        live: u64,
    ) {
        self.cpu_profiles.insert(
            id.clone(),
            CpuProfileObservation {
                profile,
                elapsed: Duration::from_secs(elapsed_secs),
                live,
            },
        );
    }

    /// Drop transient profile observations before replacing a host's complete snapshot.
    pub fn clear_cpu_profiles(&mut self) {
        self.cpu_profiles.clear();
    }

    /// Set the current counted memory use in MiB for a job.
    pub fn observe_counted_memory(&mut self, id: &JobId, mib: u64) {
        self.counted_memory.insert(id.clone(), mib);
    }

    /// Record the topology reported by this host's runner. A config reload does not rediscover it;
    /// a changed topology override takes effect when the runner starts again.
    pub fn observe_topology(&mut self, topology: Option<crate::CpuTopology>) {
        self.topology = topology;
    }

    /// The host's reported topology, if available.
    pub fn topology(&self) -> Option<&crate::CpuTopology> {
        self.topology.as_ref()
    }

    /// Internal rounding notice for a running or frozen admission.
    pub fn rounding_notice(&self, id: &JobId) -> Option<&str> {
        self.rounding_notices.get(id).map(String::as_str)
    }

    /// The host config in force.
    pub fn config(&self) -> &HostConfig {
        &self.config
    }

    /// Replace the host config. Running jobs keep what they hold; the new config applies to the
    /// jobs admitted afterwards. Turning off the start confirmation deadline disarms it for
    /// outstanding grants as well.
    pub fn reload(&mut self, config: HostConfig) {
        if config.admit_by_load.start_confirm_secs == 0 {
            self.start_confirm_deadlines.clear();
        }
        self.config = config;
        self.update_load_brake_at(self.load_at);
    }

    /// Record what the runner measured. While a filesystem has less free than the config's floor
    /// the ledger admits no new job; running jobs are never touched. An empty list is no guard.
    pub fn observe_disk(&mut self, disk: Vec<DiskSpace>) {
        self.disk = disk;
    }

    /// Record the host runner's last device-write observation.
    pub fn observe_disk_writes(&mut self, reading: Option<crate::DiskWriteReading>, now_ms: u64) {
        self.disk_writes = reading.map(|reading| (UnixMillis::from_millis(now_ms), reading));
    }

    /// The latest device-write observation, if it is under two hours old and from this UTC day.
    #[must_use]
    pub fn disk_writes(&self, now_ms: u64) -> Option<&crate::DiskWriteReading> {
        const MAX_AGE: Duration = Duration::from_hours(2);
        const UTC_DAY_MS: u64 = 86_400_000;
        let now = UnixMillis::from_millis(now_ms);
        let (at, reading) = self.disk_writes.as_ref()?;
        let sample = reading.sampled_at?;
        let fresh = |time: UnixMillis| {
            now >= time
                && now.saturating_duration_since(time) < MAX_AGE
                && now.as_millis() / UTC_DAY_MS == time.as_millis() / UTC_DAY_MS
        };
        (fresh(*at) && fresh(sample)).then_some(reading)
    }

    /// Hold the whole queue: no job is admitted until [`Ledger::release_queue`]. Jobs may still be
    /// submitted, and keep their order.
    pub fn hold_queue(&mut self, hold: QueueHold) {
        self.queue_hold = Some(hold);
    }

    /// Keep deploy holds separate so an older reader cannot restore one as a manual hold.
    pub fn hold_for_deploy(&mut self, hold: QueueHold) {
        self.deploy_hold = Some(hold);
    }

    /// End the hold of the queue; the hold that ended, or none when there was none.
    pub fn release_queue(&mut self) -> Option<QueueHold> {
        self.deploy_hold.take().or_else(|| self.queue_hold.take())
    }

    /// The hold of the whole queue, if one is in force.
    pub fn queue_hold(&self) -> Option<&QueueHold> {
        self.queue_hold.as_ref().or(self.deploy_hold.as_ref())
    }

    /// The filesystems the runner last measured.
    pub fn disk(&self) -> &[DiskSpace] {
        &self.disk
    }

    /// The first measured filesystem with less free space than the floor, if any.
    pub fn disk_short(&self) -> Option<&DiskSpace> {
        self.disk.iter().find(|space| self.config.disk.short(space))
    }

    /// The running jobs, in the order they were admitted.
    pub fn running(&self) -> &[Admission] {
        &self.running
    }

    /// The memory limits of the running and the frozen jobs, in MiB: a frozen job keeps its memory.
    pub fn held_memory_mib(&self) -> u64 {
        let frozen = self.frozen.iter().map(|job| job.admission.memory_mib);
        self.running
            .iter()
            .map(|running| running.memory_mib)
            .chain(frozen)
            .sum()
    }

    /// The ids of the waiting jobs, in the order they will be considered.
    pub fn waiting_ids(&self) -> Vec<JobId> {
        self.order().into_iter().map(|job| job.id.clone()).collect()
    }

    pub(crate) fn take_pool_queue(&mut self) -> Vec<(crate::PoolJob, bool, bool)> {
        let mut waiting = std::mem::take(&mut self.waiting);
        self.cpu_queue_since.clear();
        self.cpu_reserved = None;
        // A placement trial submits in storage order. The trial ledger reverses `first` jobs.
        waiting.sort_by_key(|job| job.seq);
        waiting.into_iter().map(Waiting::into_pool_job).collect()
    }

    pub(crate) fn take_queue_holds(&mut self) -> (Option<QueueHold>, Option<QueueHold>) {
        (self.queue_hold.take(), self.deploy_hold.take())
    }
}
