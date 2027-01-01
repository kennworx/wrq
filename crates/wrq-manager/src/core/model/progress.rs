//! Computes queue waiting reasons and model progress values.
//! Combines service blockers, ledger waits and the selected host's resource policy.

use super::{fmt, BTreeMap, Deserialize, Job, Ledger, Serialize};

pub(super) fn waiting_for(
    ledger: &wrq_core::Ledger,
    pool: Option<&wrq_core::Pool>,
    id: &wrq_core::JobId,
    waits: Option<&BTreeMap<wrq_core::JobId, String>>,
    selected: Option<&str>,
) -> Option<String> {
    let Some(pool) = pool else {
        return ledger.waiting_reason(id);
    };
    if pool.queue_hold().is_some() {
        return pool.waiting_reason(pool.hosts.keys().next()?, id);
    }
    let reasons: Vec<_> = pool
        .hosts
        .keys()
        .filter(|host| selected.is_none_or(|name| name == host.as_str()))
        .filter_map(|host| {
            let reason = pool.waiting_reason(host, id);
            let service = waits.and_then(|waits| {
                service_waiting_reason(waits, id, reason.as_deref(), Some((pool, host)))
            });
            service
                .or(reason.as_deref())
                .map(|reason| format!("{reason} on {host}"))
        })
        .collect();
    (!reasons.is_empty()).then(|| reasons.join("; "))
}

/// Where a job stands. A queued job has a `position` in the global queue and what it
/// `waiting_for`; a running TLA job has the counters and the estimate of its level series.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// Place in the queue, counted from one.
    pub position: Option<u64>,
    /// What a queued job waits for, per host when the pool has several.
    pub waiting_for: Option<String>,
    /// A running TLA job's counters and estimate.
    pub tla: Option<wrq_runner::TlaProgress>,
    /// A running TLA job against the earlier runs of its configuration: its time at its level
    /// against the previous run's, and the estimate from them. It replaces the single-run
    /// estimate in the text; a coordinator that does not send it leaves that in place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<wrq_runner::RunComparison>,
    /// For a TLA or Quint job: the disk the run history uses against its cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<crate::HistoryDisk>,
    /// For a container job the host's memory cap lowered: what it declared and what it runs with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_cap: Option<wrq_core::MemoryCap>,
    /// A running TLA or Quint job's engine workers against the CPUs it holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workers: Option<Workers>,
    /// A running TLA or Quint job's engine data against the disk cap of its size, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<DiskUse>,
}

/// A model check's engine data (scratch, recovery copy and emitted model) against its disk cap, in
/// bytes; the supervisor stops the engine when `bytes` reaches `cap_bytes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskUse {
    /// The size the supervisor last measured.
    pub bytes: u64,
    /// The cap of the job's size.
    pub cap_bytes: u64,
}

impl fmt::Display for DiskUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tenths = |bytes: u64| bytes / (1 << 30) * 10 + bytes % (1 << 30) / ((1 << 30) / 10);
        let (used, cap) = (tenths(self.bytes), tenths(self.cap_bytes));
        write!(
            f,
            "disk {}.{} of {}.{} GiB",
            used / 10,
            used % 10,
            cap / 10,
            cap % 10
        )
    }
}

/// The threads a model checker runs (its `-workers`) against the CPUs its job holds. tlx runs one
/// per CPU; TLC recovers only with the count that wrote its checkpoint, whatever the job holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workers {
    /// The engine's threads.
    pub workers: u32,
    /// The CPUs the job holds.
    pub cpus: u32,
}

impl fmt::Display for Workers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "workers {} of {} CPUs", self.workers, self.cpus)
    }
}

pub(crate) struct HostViewInput<'a> {
    pub(crate) pool: Option<&'a wrq_core::Pool>,
    pub(crate) ledger: &'a Ledger,
    pub(crate) service_waits: &'a BTreeMap<wrq_core::JobId, String>,
    pub(crate) holders: &'a [wrq_core::HolderInfo],
    pub(crate) estimate_timings: Option<&'a [wrq_core::EstimateTiming]>,
}

pub(crate) fn service_waiting_reason<'a>(
    waits: &'a BTreeMap<wrq_core::JobId, String>,
    id: &wrq_core::JobId,
    ledger_reason: Option<&str>,
    pool_host: Option<(&wrq_core::Pool, &str)>,
) -> Option<&'a str> {
    waits
        .get(id)
        .filter(|reason| {
            if reason.as_str() == crate::pool_service::SUCCESSOR_WAIT {
                !matches!(ledger_reason, Some("queue held" | "hold"))
            } else {
                match pool_host {
                    Some((pool, host)) => {
                        pool.pinned_host(id).is_none_or(|pinned| pinned == host)
                            && ledger_reason.is_none_or(is_admission)
                    }
                    None => ledger_reason.is_some_and(is_admission),
                }
            }
        })
        .map(String::as_str)
}

fn is_admission(reason: &str) -> bool {
    reason.split(';').next() == Some("admission")
}

pub(crate) fn queued_reason(
    ledger: &Ledger,
    pool: Option<&wrq_core::Pool>,
    waits: &BTreeMap<wrq_core::JobId, String>,
    job: &Job,
) -> Option<String> {
    let blocker = job.hold_text().or_else(|| {
        let id = wrq_core::JobId::new(&job.id);
        if let Some(pool) = pool {
            if pool.queue_hold().is_none() {
                // These notes apply to the job, not to one host's dry admission scan.
                let successor = crate::pool_service::SUCCESSOR_WAIT;
                if waits.get(&id).is_some_and(|reason| reason == successor) {
                    return Some(successor.into());
                }
                if let Some(build) = crate::image_admission::waiting(job) {
                    return Some(build);
                }
            }
            return waiting_for(ledger, Some(pool), &id, Some(waits), job.image_host());
        }
        let reason = ledger.waiting_reason(&id);
        if reason.as_deref().is_some_and(|text| !is_admission(text)) {
            return reason;
        }
        service_waiting_reason(waits, &id, reason.as_deref(), None)
            .map(str::to_owned)
            .or_else(|| crate::image_admission::waiting(job))
            .or(reason)
    });
    match (blocker, job.start_confirmation_note()) {
        (Some(blocker), Some(note)) if blocker != "admission" => Some(format!("{blocker}; {note}")),
        (blocker, note) => note.or(blocker),
    }
}

pub(crate) fn queued_memory_split(
    ledger: &Ledger,
    pool: Option<&wrq_core::Pool>,
    id: &wrq_core::JobId,
) -> Option<wrq_core::MemorySplit> {
    pool.map_or_else(
        || ledger.queued_memory_split(id),
        |pool| pool.queued_memory_split(id),
    )
}

pub(crate) fn memory_cap_for(
    ledger: &Ledger,
    pool: Option<&wrq_core::Pool>,
    job: &Job,
) -> Option<wrq_core::MemoryCap> {
    if job.tla.is_some() {
        return None;
    }
    let file = wrq_core::JobFile::parse_saved(&job.job_file).ok()?;
    let declared = file.job(&job.name).ok()?.resources.memory.bytes();
    let declared_mib = declared.div_ceil(1 << 20);
    if let Some(cap_mib) = job
        .attempt
        .as_ref()
        .map(|attempt| attempt.memory_limit.div_ceil(1 << 20))
        .or_else(|| job.admitted.as_ref().map(|admitted| admitted.memory_mib))
    {
        return (declared_mib > cap_mib).then_some(wrq_core::MemoryCap {
            declared_mib,
            cap_mib,
            pool_alternative_mib: None,
            exclusive_cpu: job
                .admitted
                .as_ref()
                .map(|admitted| admitted.pool_size.is_none()),
        });
    }
    let id = wrq_core::JobId::new(&job.id);
    if pool
        .map_or_else(
            || ledger.queued_tmpfs_memory_mib(&id),
            |pool| pool.queued_tmpfs_memory_mib(&id),
        )
        .is_some()
    {
        return None;
    }
    pool.map_or(Some(ledger), |pool| {
        job.host
            .as_ref()
            .and_then(|host| pool.hosts.get(host))
            .map(|host| &host.ledger)
    })?
    .preview_container_cap(&id, declared_mib)
}

impl HostViewInput<'_> {
    pub(crate) fn waiting_ids(&self) -> Vec<wrq_core::JobId> {
        self.pool
            .map_or_else(|| self.ledger.waiting_ids(), wrq_core::Pool::waiting_ids)
    }
}

// Zero means the placement is confirmed but no move time was recorded.
pub(super) fn confirmed_reclaim_time(job: &Job, share: &wrq_core::TestsShare) -> Option<u64> {
    if share.lent || job.lent_placement_unknown {
        return None;
    }
    match &job.lent_move {
        Some(moved) => (moved.cpu_ids == share.ids).then_some(moved.at_ms),
        // Legacy staged borrowers could be reclaimed without issuing a move.
        None => job
            .lent_launch_cpus
            .as_ref()
            .filter(|ids| ids.iter().all(|id| share.ids.contains(id)))
            .map(|_| 0),
    }
}
