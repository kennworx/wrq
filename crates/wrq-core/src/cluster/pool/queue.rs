//! Global pool queue submission, ordering, and retained inputs.
//! Validates structural fit while preserving FIFO and recovery order.

use super::{JobId, JobKind, JobRequest, Ledger, Pool, PoolError, PoolJob, PoolJobSource};
use std::collections::BTreeSet;

impl Pool {
    /// Move an existing combined ledger's queue into a new pool without re-submitting it.
    /// The caller supplies the placement metadata and keeps the remaining reservations on
    /// the original host. Previously accepted jobs may wait for the new policy to permit them.
    ///
    /// # Errors
    /// Returns a description error; discard the partially converted pool and ledger in that case.
    pub fn import_combined_queue<E>(
        &mut self,
        ledger: &mut Ledger,
        mut describe: impl FnMut(&mut PoolJob) -> Result<(), E>,
    ) -> Result<(), E> {
        (self.queue_hold, self.deploy_hold) = ledger.take_queue_holds();
        for (mut job, first, held) in ledger.take_pool_queue() {
            describe(&mut job)?;
            if first {
                self.first.insert(job.request.id.clone());
            }
            if held {
                self.held.insert(job.request.id.clone());
            }
            self.waiting.push(job);
        }
        Ok(())
    }

    /// Enqueue a job that could fit at least one configured host. Refuse absent platforms in
    /// a mixed pool, and resolve an absent list to a one-platform pool's platform.
    pub fn submit(&mut self, mut job: PoolJob) -> Result<(), PoolError> {
        self.submission_hosts(&mut job)?;
        self.waiting.push(job);
        Ok(())
    }

    /// Validate structural fit and return candidate hosts for intake reservations. Accept lists
    /// are checked at placement so jobs can queue before forge metadata resolves.
    pub fn submission_hosts(&self, job: &mut PoolJob) -> Result<BTreeSet<String>, PoolError> {
        if job.requires_privileged
            && !self
                .hosts
                .values()
                .any(|host| host.ledger.config().allow_privileged)
        {
            return Err(PoolError(
                "privileged job requires host allow_privileged = true; no pool host allows it"
                    .into(),
            ));
        }
        let platforms: BTreeSet<_> = self
            .hosts
            .values()
            .map(|host| host.platform.clone())
            .collect();
        if job.request.kind == JobKind::Container && job.platforms.is_none() {
            if platforms.len() > 1 {
                return Err(PoolError(format!(
                    "job {}: platforms is required; pool platforms: {}",
                    job.request.id,
                    platforms.into_iter().collect::<Vec<_>>().join(", ")
                )));
            }
            job.platforms = Some(platforms.iter().cloned().collect());
        }
        if self
            .waiting
            .iter()
            .any(|other| other.request.id == job.request.id)
            || self.hosts.values().any(|host| {
                host.ledger.running().iter().any(|a| a.id == job.request.id)
                    || host.ledger.is_frozen(&job.request.id)
            })
        {
            return Err(PoolError(format!(
                "job {} is already in the pool",
                job.request.id
            )));
        }
        let hosts: BTreeSet<_> = self
            .hosts
            .iter()
            .filter(|(_, host)| host.suits(job))
            .map(|(name, _)| name.clone())
            .collect();
        if hosts.is_empty() {
            if job.tmpfs_mib != 0 {
                if let Some((host, error)) = self
                    .hosts
                    .values()
                    .filter(|host| host.matches_host(job))
                    .find_map(|host| {
                        job.submit_to(&mut host.ledger.empty_for_capacity(), false, false)
                            .err()
                            .map(|error| (&host.name, error))
                    })
                {
                    return Err(PoolError(format!("no pool host fits: {host}: {error}")));
                }
            }
            return Err(PoolError(format!(
                "job {}: no host fits kind, platforms, pin and capacity; pool platforms: {}",
                job.request.id,
                platforms.into_iter().collect::<Vec<_>>().join(", ")
            )));
        }
        Ok(hosts)
    }

    /// Queue an explicit recovery first on its pinned host. Capacity and lending still apply.
    pub fn submit_first(&mut self, job: PoolJob) -> Result<(), PoolError> {
        let id = job.request.id.clone();
        self.submit(job)?;
        self.first.insert(id);
        Ok(())
    }

    /// Mark a waiting job as critical so it bypasses numeric priority, non-critical
    /// reservations, and skip-ahead.
    pub fn mark_critical(&mut self, id: &JobId) {
        if self.waiting.iter().any(|job| &job.request.id == id) {
            self.critical.insert(id.clone());
        }
    }

    pub(super) fn order(&self) -> Vec<&PoolJob> {
        Self::ordered(&self.waiting, &self.first, &self.critical)
    }

    pub(super) fn ordered<'a>(
        waiting: &'a [PoolJob],
        first: &BTreeSet<JobId>,
        critical: &BTreeSet<JobId>,
    ) -> Vec<&'a PoolJob> {
        let mut jobs: Vec<(usize, &'a PoolJob)> = waiting.iter().enumerate().collect();
        jobs.sort_by_key(|(index, job)| {
            let is_critical = critical.contains(&job.request.id);
            let is_first = first.contains(&job.request.id);
            let first_only = is_first && !is_critical;
            let priority = job
                .request
                .priority
                .unwrap_or_else(|| job.request.kind.default_priority());
            (
                std::cmp::Reverse(is_critical),
                std::cmp::Reverse(is_first),
                std::cmp::Reverse(if first_only { 0 } else { priority }),
                if first_only {
                    usize::MAX - *index
                } else {
                    *index
                },
            )
        });
        jobs.into_iter().map(|(_, job)| job).collect()
    }

    /// Restore the CI marker in records written before the pool stored it.
    pub fn restore_ci(&mut self, id: &JobId) {
        for job in self.waiting.iter_mut().filter(|job| &job.request.id == id) {
            job.ci = true;
        }
        if let Some((job, _)) = self.pending_starts.get_mut(id) {
            job.ci = true;
        }
    }

    /// Refresh source metadata on a queued job or on the inputs retained for a start retry.
    pub fn update_job_source(&mut self, id: &JobId, source: PoolJobSource) {
        let job = self
            .waiting
            .iter_mut()
            .find(|job| &job.request.id == id)
            .or_else(|| self.pending_starts.get_mut(id).map(|(job, _)| job));
        if let Some(job) = job {
            job.source = Some(source);
        }
    }

    /// Restore the engine log charge when opening an older pool snapshot.
    pub fn restore_log_reserve(&mut self, id: &JobId, mib: impl Fn() -> u64) {
        for job in self
            .waiting
            .iter_mut()
            .filter(|job| &job.request.id == id)
            .chain(self.pending_starts.get_mut(id).map(|(job, _)| job))
        {
            if job.log_reserve_mib == 0 {
                job.log_reserve_mib = mib();
            }
        }
        for host in self.hosts.values_mut() {
            host.ledger.restore_log_reserve(id, &mib);
        }
    }

    /// Restore a missing job-file name on an older waiting record.
    pub fn restore_waiting_name(&mut self, id: &JobId, name: &str) {
        if let Some(job) = self.waiting.iter_mut().find(|job| &job.request.id == id) {
            if job.name.is_none() {
                job.name = Some(name.to_owned());
            }
        }
    }

    /// Global priority/FIFO order, independent of host choice.
    pub fn waiting_ids(&self) -> Vec<JobId> {
        self.order()
            .iter()
            .map(|job| job.request.id.clone())
            .collect()
    }

    /// The full queued memory demand of a container job with tmpfs, in MiB.
    pub fn queued_tmpfs_memory_mib(&self, id: &JobId) -> Option<u64> {
        self.queued_memory_split(id)
            .map(crate::MemorySplit::total_mib)
    }

    /// The declared memory and tmpfs reservation of a waiting or pending container job with tmpfs.
    pub fn queued_memory_split(&self, id: &JobId) -> Option<crate::MemorySplit> {
        let job = self
            .waiting
            .iter()
            .find(|job| &job.request.id == id)
            .or_else(|| self.pending_starts.get(id).map(|(job, _)| job))?;
        job.request
            .memory_mib
            .filter(|_| job.tmpfs_mib != 0)
            .map(|memory_mib| crate::MemorySplit {
                memory_mib,
                tmpfs_mib: job.tmpfs_mib,
            })
    }

    /// Waiting jobs in submission order, for pure read-only policy evaluation.
    #[must_use]
    pub fn waiting_jobs(&self) -> &[PoolJob] {
        &self.waiting
    }

    /// Whether a waiting job is currently individually held.
    #[must_use]
    pub fn is_held(&self, id: &JobId) -> bool {
        self.held.contains(id)
    }

    /// Waiting requests, for refreshing host-specific admission observations.
    pub fn waiting_requests(&self) -> impl Iterator<Item = &JobRequest> {
        self.waiting.iter().map(|job| &job.request)
    }
}
