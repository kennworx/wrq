//! Computes job lifecycle, placement and public-view facts.
//! Derives these values from retained job records and current ledger grants.

use super::{
    Admitted, Attempt, CpuHistory, DiskUse, ForgeSource, Job, Outcome, Phase,
    ATTEMPT_CLEANUP_PENDING,
};
use std::time::Duration;
use wrq_core::UnixMillis;

const CPU_READING_FRESHNESS: Duration = Duration::from_secs(40);

impl Job {
    pub(crate) fn pool_source(&self, legacy_forge: Option<&str>) -> wrq_core::PoolJobSource {
        let mut source = self.source.for_pool(
            self.forgejo
                .as_ref()
                .map(|forge| (forge, self.forgejo_job_named)),
        );
        if let Some(forge) = &mut source.forge {
            forge.forge_name = forge
                .forge_name
                .take()
                .or_else(|| legacy_forge.map(str::to_owned));
        }
        source
    }

    /// Keep timing and end evidence when an observation succeeds.
    pub(crate) fn record_observed_attempt(&mut self, result: &anyhow::Result<wrq_runner::Attempt>) {
        if let Ok(attempt) = result {
            self.record_attempt_end(attempt);
        }
    }

    /// Keep the first end evidence reported for an attempt.
    pub(super) fn record_attempt_end(&mut self, attempt: &wrq_runner::Attempt) {
        let number = self.attempt_number;
        let started_at = UnixMillis::from_millis(attempt.started_ms);
        if let Some(previous) = number.checked_sub(1).and_then(|n| {
            self.attempts
                .iter_mut()
                .find(|row| u64::from(row.attempt) == n)
        }) {
            if previous.waited_s.is_none() {
                previous.waited_s = previous
                    .ended_at
                    .filter(|&end| started_at >= end)
                    .map(|end| started_at.saturating_duration_since(end).as_secs());
            }
        }
        if let Some(end) = &attempt.end {
            if let Err(index) = self
                .attempts
                .binary_search_by_key(&end.attempt, |row| row.attempt)
            {
                let mut row = end.clone();
                row.started_at = Some(started_at);
                row.ended_at = attempt.ended_ms.map(UnixMillis::from_millis);
                self.attempts.insert(index, row);
            }
        }
    }

    /// Add a settled attempt once; unknown attempts contribute no known bytes.
    pub(crate) fn record_attempt_bytes(&mut self, previous: Phase, attempt: &wrq_runner::Attempt) {
        if matches!(previous, Phase::Ended | Phase::Paused) {
            return;
        }
        if let Some(bytes) = attempt.written_bytes {
            self.written_bytes = Some(self.written_bytes.unwrap_or(0).saturating_add(bytes));
        }
        if let Some(bytes) = attempt.log_bytes {
            self.log_bytes = Some(self.log_bytes.unwrap_or(0).saturating_add(bytes));
        }
    }

    pub(super) fn legacy_log_reserve_mib(&self) -> u64 {
        if self.tla.is_some() || self.is_ci() {
            return wrq_core::ENGINE_LOG_CAP_MIB;
        }
        let count = || -> Option<usize> {
            let file = wrq_core::JobFile::parse_saved(&self.job_file).ok()?;
            let job = file.job(&self.name).ok()?;
            let compose = crate::submit::saved_compose(&self.tree, &job.compose).ok()?;
            Some(compose.started_by(&job.service).ok()?.len())
        };
        count().map_or_else(
            || {
                eprintln!(
                    "wrq: job {}: engine log reserve unknown; saved Compose graph unavailable",
                    self.id
                );
                u64::MAX
            },
            |n| n as u64 * wrq_core::ENGINE_LOG_CAP_MIB,
        )
    }

    /// Group container figures by their stable identity, when known at admission.
    pub(crate) fn figures_key(&self) -> Option<crate::run_figures::FiguresKey> {
        if let Some(ci) = &self.ci {
            let source = self.forgejo.as_ref()?;
            if source.repo_id == 0 {
                return None;
            }
            return Some(self.ci_figures_key(source, ci.workflow_id.clone()?, ci.scoped_history));
        }
        if self.github_ci.is_some() || self.gitlab_ci.is_some() || self.gitea_ci.is_some() {
            let source = self.forgejo.as_ref()?;
            if source.repo_id == 0 {
                return None;
            }
            return Some(self.ci_figures_key(source, self.name.clone(), true));
        }
        let container = wrq_core::JobFile::parse_saved(&self.job_file)
            .and_then(|file| file.kind(&self.name))
            .ok()
            == Some(wrq_core::Kind::Container);
        container.then(|| crate::run_figures::FiguresKey::Container {
            project: self.source.project.clone(),
            job: self.name.clone(),
        })
    }

    /// Group a waiting job by the workflow known before admission freezes it.
    pub(crate) fn waiting_figures_key(&self) -> Option<crate::run_figures::FiguresKey> {
        if let Some(ci) = &self.ci {
            let source = self.forgejo.as_ref()?;
            if source.repo_id == 0 {
                return None;
            }
            return Some(self.ci_figures_key(
                source,
                source.workflow_id.clone()?,
                ci.scoped_history,
            ));
        }
        if self.github_ci.is_some() || self.gitlab_ci.is_some() || self.gitea_ci.is_some() {
            return self.figures_key();
        }
        self.figures_key()
    }

    pub(super) fn ci_figures_key(
        &self,
        source: &ForgeSource,
        workflow: String,
        scoped: bool,
    ) -> crate::run_figures::FiguresKey {
        use crate::run_figures::FiguresKey;
        // Legacy CI ids keep using the legacy history. Scoped CI ids use only their forge's history.
        let forge_name = source.forge_name.as_ref().filter(|_| scoped);
        if let Some(forge_name) = forge_name {
            FiguresKey::NamedCi {
                forge_name: forge_name.clone(),
                repo_id: source.repo_id,
                workflow,
                job: self.name.clone(),
            }
        } else {
            FiguresKey::Ci {
                repo_id: source.repo_id,
                workflow,
                job: self.name.clone(),
            }
        }
    }

    pub(crate) fn invalidate_cpu_inventory(&mut self) {
        if let Some(attempt) = &mut self.attempt {
            attempt.usage.running_container_ids = None;
        }
    }

    pub(crate) fn freeze_ready(&self) -> bool {
        if self.is_ci() {
            return self.ci_freeze_ready;
        }
        wrq_core::JobFile::parse_saved(&self.job_file)
            .is_ok_and(|file| file.job(&self.name).is_ok_and(|job| job.freeze))
    }

    /// Pin the job to what the ledger admitted it with. `cap_secs` and `disk_cap_mib` are the time
    /// cap and the disk cap of its size in the config of the host that admitted it; a container job
    /// has neither.
    pub(crate) fn record_admission(
        &mut self,
        admission: &wrq_core::Admission,
        cap_secs: Option<u64>,
        disk_cap_mib: Option<u64>,
    ) {
        if let Some(ci) = &mut self.ci {
            ci.workflow_id = self
                .forgejo
                .as_ref()
                .and_then(|source| source.workflow_id.clone());
        }
        self.cpu_ids.clone_from(&admission.cpus);
        self.admitted_ms = Some(crate::service::now());
        self.admitted = Some(Admitted {
            cpus: u32::try_from(admission.cpu_count()).unwrap_or(u32::MAX),
            cpu_rounded_from: admission.cpu_rounded_from,
            cpu_rounding: admission.cpu_rounded_from.map(|asked| {
                format!(
                    "asked {asked} CPU{}, got {}: whole cores",
                    if asked == 1 { "" } else { "s" },
                    admission.cpu_count()
                )
            }),
            pool_size: admission
                .tests_pool
                .as_ref()
                .map(|share| u32::try_from(share.ids.len()).unwrap_or(u32::MAX)),
            pool_lent: admission
                .tests_pool
                .as_ref()
                .is_some_and(|share| share.lent),
            memory_mib: admission.memory_mib,
            cap_secs,
            disk_cap_mib,
        });
    }

    /// Effective `(started_ms, ended_ms)` for elapsed-time views: the current attempt's timestamps
    /// once started (`started_ms > 0`) or ended, or the job's admission timestamp while
    /// `Running`/`Stopping` before the runner reports a started attempt.
    pub(crate) fn active_timestamps(&self) -> Option<(UnixMillis, Option<UnixMillis>)> {
        if let Some(attempt) = self
            .attempt
            .as_ref()
            .filter(|a| a.started_ms > 0 || a.ended_ms.is_some())
        {
            return Some((attempt.started_at(), attempt.ended_at()));
        }
        matches!(self.phase, Phase::Running | Phase::Stopping)
            .then_some(self.admitted_ms)
            .flatten()
            .map(|start| (UnixMillis::from_millis(start), self.ended_at()))
    }

    pub(crate) fn ended_at(&self) -> Option<UnixMillis> {
        self.ended_ms.map(UnixMillis::from_millis)
    }

    /// The memory limit from an observed attempt or its retained admission, in bytes.
    pub(crate) fn retained_memory_bytes(&self) -> Option<u64> {
        self.attempt
            .as_ref()
            .map(|attempt| attempt.memory_limit)
            .filter(|&limit| limit != 0)
            .or_else(|| {
                self.admitted
                    .as_ref()
                    .map(|admitted| admitted.memory_mib.saturating_mul(1 << 20))
            })
    }

    /// A reservation by itself does not establish where the containers run.
    pub(crate) fn lent_placement(&self, ledger: &wrq_core::Ledger) -> Option<&'static str> {
        if !self.admitted.as_ref().is_some_and(|a| a.pool_lent)
            || !matches!(self.phase, Phase::Running | Phase::Stopping)
        {
            return None;
        }
        if self.lent_placement_unknown
            || self
                .pool_placement_stale
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Some("unknown");
        }
        if self.attempt.is_none() || self.lent_growth_pending.is_some() {
            return Some("pending");
        }
        Some(match &self.lent_move {
            Some(moved)
                if ledger
                    .config()
                    .tests_pool()
                    .is_some_and(|p| p.cpus == moved.cpu_ids) =>
            {
                "tests"
            }
            Some(moved) => {
                let id = wrq_core::JobId::new(&self.id);
                let matches_share = ledger
                    .running()
                    .iter()
                    .find(|admission| admission.id == id)
                    .and_then(|admission| admission.tests_pool.as_ref())
                    .is_some_and(|share| share.lent && share.ids == moved.cpu_ids);
                if matches_share {
                    "lent"
                } else {
                    "unknown"
                }
            }
            _ => "unknown",
        })
    }

    /// The engine data of the running attempt, as its latest sample measured it, against the disk
    /// cap the job was admitted with; none without a cap or before the first sample.
    pub(crate) fn disk_use(&self) -> Option<DiskUse> {
        let cap_mib = self.admitted.as_ref()?.disk_cap_mib?;
        let sample = self.attempt.as_ref()?.level_series.last()?;
        Some(DiskUse {
            bytes: sample.resources.disk_bytes,
            cap_bytes: cap_mib << 20,
        })
    }

    /// Why the job is paused; `None` unless it is in the paused phase with a pause for outcome.
    pub fn pause_kind(&self) -> Option<wrq_runner::PauseKind> {
        match &self.outcome {
            Some(Outcome::Paused(pause)) if self.phase == Phase::Paused => Some(pause.kind),
            _ => None,
        }
    }

    /// The checkpoint the job is kept for: one that an ended job no longer holds.
    pub(crate) fn kept_checkpoint(&self) -> Option<&wrq_runner::Checkpoint> {
        self.checkpoint
            .as_ref()
            .filter(|_| self.phase != wrq_runner::Phase::Ended)
    }

    pub(crate) fn start_confirmation_note(&self) -> Option<String> {
        if self.start_reconciled {
            Some("start reconciled: runner confirmed the attempt was already running".into())
        } else {
            self.start_not_confirmed_secs
                .map(|secs| format!("start not confirmed after {secs} s"))
        }
    }

    pub(crate) fn rejects_start_report(&self, attempt: &Attempt) -> bool {
        self.start_not_confirmed_secs.is_some() && attempt.id != self.attempt_id()
    }

    /// Storage and container identity of the current attempt; the job id remains its content id.
    pub(crate) fn attempt_id(&self) -> String {
        self.attempt_id_at(self.attempt_number)
    }

    pub(crate) fn launch_id(&self) -> String {
        if self.is_ci() {
            self.id.clone()
        } else {
            self.attempt_id()
        }
    }

    pub(crate) fn checks_launch_settlement(&self) -> bool {
        self.direct_lent_launch_cpus.is_some()
            || wrq_core::JobFile::parse_saved(&self.job_file).is_ok_and(|file| {
                file.job(&self.name)
                    .is_ok_and(|job| job.tools && job.image.is_some())
            })
    }

    pub(crate) fn attempt_id_at(&self, number: u64) -> String {
        if number == 0 {
            self.id.clone()
        } else {
            format!("{}-{number}", self.id)
        }
    }

    /// Last submission in the requested worktree, or across sources when no scope is given.
    pub(crate) fn submitted_in(&self, worktree: Option<&str>) -> u64 {
        self.references
            .iter()
            .filter(|reference| worktree.is_none_or(|tree| tree == reference.source.worktree))
            .filter_map(|reference| reference.submitted_ms)
            .max()
            .unwrap_or(self.submitted_ms)
    }

    pub(crate) fn settled_lease_history(&self) -> bool {
        self.placement_lease.is_some()
            && self.phase == Phase::Ended
            && self.contact != wrq_core::JobContact::HostLost
            && self.attempt.is_some()
    }

    pub(crate) fn is_cleaning_up(&self) -> bool {
        matches!(self.phase, Phase::Running | Phase::Stopping)
            && (self.cleaning_up || self.fault.as_deref() == Some(ATTEMPT_CLEANUP_PENDING))
    }

    /// Keep the known wire phase until the attempt can be settled.
    pub(crate) fn reported_phase(&self) -> Phase {
        if self.is_cleaning_up() {
            Phase::Stopping
        } else {
            self.phase
        }
    }

    /// The last successful CPU reading's age, or None if the job has never been sampled.
    #[must_use]
    pub fn cpu_reading_age_ms(&self, now: u64) -> Option<u64> {
        self.cpu_reading_age(UnixMillis::from_millis(now))
            .map(|age| u64::try_from(age.as_millis()).unwrap_or(u64::MAX))
    }

    fn cpu_reading_age(&self, now: UnixMillis) -> Option<Duration> {
        (self.meter.used_at_ms != 0)
            .then(|| now.saturating_duration_since(UnixMillis::from_millis(self.meter.used_at_ms)))
    }

    /// Whether a recent CPU reading excludes a running container.
    #[must_use]
    pub fn cpu_reading_partial(&self, now: u64) -> bool {
        self.cpu_reading_age(UnixMillis::from_millis(now))
            .is_some_and(|age| age <= CPU_READING_FRESHNESS)
            && self
                .attempt
                .as_ref()
                .is_some_and(|attempt| attempt.usage.cpu_reading_partial)
    }

    /// Why the current CPU reading is partial or unavailable.
    #[must_use]
    pub fn cpu_reading_reason(&self, now: u64) -> Option<&str> {
        if self.is_cleaning_up() || !matches!(self.phase, Phase::Running | Phase::Stopping) {
            return None;
        }
        self.attempt
            .as_ref()
            .and_then(|attempt| attempt.usage.cpu_reading_reason.as_deref())
            .or_else(
                || match self.cpu_reading_age(UnixMillis::from_millis(now)) {
                    None => Some("not sampled yet"),
                    Some(age) if age > CPU_READING_FRESHNESS => {
                        Some("sampler has not reported a recent reading")
                    }
                    Some(_) => None,
                },
            )
    }

    /// The pool owns queued assignments. Expose that same host after a probe,
    /// release or requeue, retaining the string when the pin hasn't changed.
    pub(crate) fn sync_queued_host(&mut self, pool: Option<&wrq_core::Pool>, id: &wrq_core::JobId) {
        let selected = pool.and_then(|pool| pool.pinned_host(id));
        if self.host.as_deref() != selected {
            self.host = selected.map(str::to_owned);
        }
    }

    /// Only direct container jobs use the queued host for image preparation.
    pub(crate) fn image_host(&self) -> Option<&str> {
        self.host
            .as_deref()
            .filter(|_| self.tla.is_none() && !self.is_ci())
    }

    /// Whether this job came from a CI forge (Forgejo, GitHub, GitLab, or Gitea).
    pub(crate) fn is_ci(&self) -> bool {
        self.ci.is_some()
            || self.github_ci.is_some()
            || self.gitlab_ci.is_some()
            || self.gitea_ci.is_some()
    }

    /// Human-readable CI job kind label for diagnostics.
    pub(crate) fn ci_kind_label(&self) -> &'static str {
        if self.github_ci.is_some() {
            "GitHub CI job"
        } else if self.gitlab_ci.is_some() {
            "GitLab CI job"
        } else if self.gitea_ci.is_some() {
            "Gitea CI job"
        } else {
            "Forgejo one-job"
        }
    }

    /// Remove the private lease and raw declaration from public responses.
    pub(crate) fn public(&self) -> Self {
        let mut job = self.clone();
        job.cleaning_up = self.is_cleaning_up();
        job.phase = self.reported_phase();
        job.prior_level_series.clear();
        job.run.resumed_ms = None;
        if let Some(attempt) = &mut job.attempt {
            attempt.cpu_history = CpuHistory::default();
        }
        if job.lease.is_none()
            || matches!(job.phase, Phase::Ended | Phase::Paused | Phase::Stopping)
        {
            job.lease_until = 0;
        }
        job.lease = None;
        job.placement_preparation = None;
        job.placement_lease = None;
        job.lease_window_ms = None;
        job.checkpoint_workers = self.tlc_checkpoint_cpus().ok().flatten();
        job.next_steps = self.paused_report();
        job.job_file.clear();
        job.ci = None;
        job.github_ci = None;
        job.gitlab_ci = None;
        job.gitea_ci = None;
        job.ci_freeze_ready = false;
        job.forgejo_log_checked = false;
        job.forgejo_trigger_pending = false;
        job
    }
}
