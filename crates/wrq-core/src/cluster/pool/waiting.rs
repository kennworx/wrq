//! Per-host waiting views and placement blockers.
//! Builds ledger views from the global queue without committing admissions.

use super::{JobId, JobKind, Pool, PoolJob, PoolWaitingView, SubmitError};

impl Pool {
    /// Prepare ordered waiting jobs and host ledgers once for a publication.
    #[must_use]
    pub fn waiting_view<'a>(&'a self, holders: &'a [crate::HolderInfo]) -> PoolWaitingView<'a> {
        let order = self.order();
        let ledgers = self
            .hosts
            .iter()
            .map(|(name, host)| {
                let mut ledger = host.ledger.clone();
                for job in &self.waiting {
                    if host.available && !self.draining.contains(name) && host.eligible(job) {
                        let id = &job.request.id;
                        let submitted = job.submit_to(
                            &mut ledger,
                            self.first.contains(id),
                            self.critical.contains(id),
                        );
                        if submitted.is_ok() && self.held.contains(id) {
                            ledger.hold(id);
                        }
                    }
                }
                (name.clone(), ledger)
            })
            .collect();
        let no_host_reasons = order.iter().map(|job| self.no_host_reason(job)).collect();
        PoolWaitingView {
            pool: self,
            order,
            ledgers,
            no_host_reasons,
            holders,
        }
    }

    pub(super) fn no_host_reason(&self, job: &PoolJob) -> Option<String> {
        let reasons: Option<Vec<_>> = self
            .hosts
            .iter()
            .map(|(name, host)| {
                host.exclusion(job)
                    .or_else(|| self.draining.contains(name).then(|| "host draining".into()))
                    .map(|reason| format!("{name}: {reason}"))
            })
            .collect();
        reasons.map(|reasons| format!("no host can run it: {}", reasons.join("; ")))
    }

    /// Whether any host fits the waiting job's placement rules and an additional
    /// service capability check, independent of current load or contact.
    pub fn has_eligible_waiting_host(&self, id: &JobId, compatible: impl Fn(&str) -> bool) -> bool {
        self.waiting
            .iter()
            .find(|job| &job.request.id == id)
            .is_some_and(|job| {
                self.hosts
                    .values()
                    .any(|host| compatible(&host.name) && host.eligible(job) && host.suits(job))
            })
    }

    /// Explain why one waiting job cannot currently be admitted on a configured host.
    pub fn waiting_reason(&self, host_name: &str, id: &JobId) -> Option<String> {
        let host = self.hosts.get(host_name)?;
        if host.ledger.is_frozen(id) {
            return host.ledger.waiting_reason(id);
        }
        let job = self.waiting.iter().find(|job| &job.request.id == id)?;
        if self.queue_hold().is_some() {
            return Some("queue held".into());
        }
        if self.held.contains(id) {
            return Some("hold".into());
        }
        if let Some(pinned) = &job.pinned {
            if pinned != host_name {
                return Some(format!("pinned to {pinned}"));
            }
        }
        if !host.kinds.contains(&job.request.kind) {
            return Some("kind not supported".into());
        }
        if job.request.kind == JobKind::Container
            && job
                .platforms
                .as_ref()
                .is_some_and(|platforms| !platforms.contains(&host.platform))
        {
            return Some(format!("platform {} not supported", host.platform));
        }
        if let Some(reason) = host.accept_exclusion(job) {
            return Some(reason);
        }
        if self.draining.contains(host_name) {
            return Some("host draining".into());
        }
        if !host.available {
            return Some("runner unavailable".into());
        }
        if job.requires_privileged && !host.ledger.config().allow_privileged {
            return Some("host allow_privileged = true required".into());
        }

        let order = self.order();
        let target_position = order.iter().position(|queued| &queued.request.id == id)?;
        let mut ledger = host.ledger.clone();
        for queued in &self.waiting {
            if host.eligible(queued) {
                let submitted = queued.submit_to(
                    &mut ledger,
                    self.first.contains(&queued.request.id),
                    self.critical.contains(&queued.request.id),
                );
                if self.held.contains(&queued.request.id) {
                    ledger.hold(&queued.request.id);
                }
                if let Err(error) = submitted {
                    if queued.request.id == *id {
                        return Some(match error {
                            SubmitError::NeverFits { field, .. } => field.into(),
                            cap @ SubmitError::TmpfsCap { .. } => cap.to_string(),
                            _ => "admission".into(),
                        });
                    }
                }
            }
        }
        if let Some(reason) = ledger.memory_hold_reason(id) {
            return Some(reason);
        }
        if let Some(next) = ledger.clone().admit_matching(|_| true) {
            if next.id == *id {
                return None;
            }
            if order
                .iter()
                .position(|queued| queued.request.id == next.id)
                .is_some_and(|position| position < target_position)
            {
                return Some("earlier queued job".into());
            }
        }
        ledger
            .waiting_reason(id)
            .filter(|reason| reason != "admission")
    }
}
