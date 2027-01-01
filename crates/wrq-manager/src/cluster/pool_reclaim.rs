//! Confirm borrower moves on the placed host without blocking the coordinator tick.
use crate::{
    jobs::Jobs,
    runner_transport::{PlacementMove, RunnerRequest, Runners, MOVE_CPUSET},
};
use anyhow::{ensure, Context, Result};
use std::{collections::BTreeMap, thread::JoinHandle, time::Instant};
use wrq_core::{Ledger, ReclaimPlan};

#[derive(Default)]
pub(crate) struct Reclaims(BTreeMap<String, Pending>);

impl Reclaims {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
impl Reclaims {
    pub(crate) fn join_all(&mut self) {
        for pending in std::mem::take(&mut self.0).into_values() {
            drop(pending.reply.join().expect("reclaim thread panicked"));
        }
    }
}

struct Pending {
    model: wrq_core::JobId,
    moves: Vec<(String, PlacementMove)>,
    reply: JoinHandle<Result<crate::runner_transport::RunnerReply>>,
}

#[derive(Default)]
pub(crate) struct Dispatch(BTreeMap<String, Batch>);

struct Batch {
    model: wrq_core::JobId,
    moves: Vec<(String, PlacementMove)>,
    remote: std::sync::Arc<dyn crate::runner_transport::RunnerClient>,
    requests: Vec<RunnerRequest>,
}

impl Dispatch {
    pub(crate) fn needs_save(&self) -> bool {
        !self.0.is_empty()
    }

    pub(crate) fn send(self, pending: &mut Reclaims) {
        for (host, batch) in self.0 {
            let Batch {
                model,
                moves,
                remote,
                requests,
            } = batch;
            let reply = wrq_runner::spawn_named("pool-reclaim", move || {
                let mut result = Ok(crate::runner_transport::RunnerReply::default());
                for request in requests {
                    let reply = remote.call(&request).and_then(|reply| {
                        ensure!(
                            reply.host == request.expected_host,
                            "reply from a different host"
                        );
                        Ok(reply)
                    });
                    result = result.and(reply);
                }
                result
            });
            pending.0.insert(
                host,
                Pending {
                    model,
                    moves,
                    reply,
                },
            );
        }
    }
}

pub(crate) struct Confirmation<'a> {
    pub pending: &'a mut Reclaims,
    pub dispatch: &'a mut Dispatch,
    pub deadlines: &'a mut crate::lend_reclaim::Deadlines,
    pub at: Instant,
    pub remotes: &'a Runners,
    pub coverage: &'a BTreeMap<String, wrq_runner::Coverage>,
    pub applied: Vec<ReclaimPlan>,
    pub changed: bool,
}

impl Confirmation<'_> {
    pub(crate) fn confirm(
        &mut self,
        jobs: &Jobs,
        host: &str,
        ledger: &mut Ledger,
        plan: &ReclaimPlan,
    ) -> bool {
        let result = self.request(jobs, host, ledger, plan);
        let waiting = match result {
            Ok(true) => {
                ledger.note_reclaim(&plan.job, None);
                self.applied.push(plan.clone());
                return true;
            }
            Ok(false) => Ok(()),
            Err(error) => {
                self.changed = true;
                Err(error.to_string())
            }
        };
        self.deadlines
            .waiting(host, ledger, plan, (self.at, self.at), waiting);
        false
    }

    fn request(
        &mut self,
        jobs: &Jobs,
        host: &str,
        ledger: &mut Ledger,
        plan: &ReclaimPlan,
    ) -> Result<bool> {
        if self.dispatch.0.contains_key(host) {
            return Ok(false);
        }
        let instance = &self
            .coverage
            .get(host)
            .context("runner instance not yet known")?
            .instance;
        let moves = plan
            .borrowers
            .iter()
            .map(|id| {
                let job = jobs
                    .get(&id.to_string())
                    .filter(|job| job.host.as_deref() == Some(host) && job.attempt.is_some())
                    .with_context(|| format!("{id}: borrower start not confirmed"))?;
                // No growth request, including one delayed across a restart, can undo reclaim.
                Ok((
                    job.attempt_id(),
                    PlacementMove {
                        instance: instance.clone(),
                        generation: u64::MAX,
                        cpus: plan.general_cpus.clone(),
                        lent: false,
                    },
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        if let Some(pending) = self.pending.0.get(host) {
            if !pending.reply.is_finished() {
                return Ok(false);
            }
            let pending = self
                .pending
                .0
                .remove(host)
                .expect("finished reclaim exists");
            if pending.model == plan.job && pending.moves == moves {
                return crate::pool_service::join(pending.reply).map(|_| true);
            }
        }
        let remote = self.remotes.get(host).context("runner missing")?.clone();
        let requests = moves
            .iter()
            .map(|(id, placement)| {
                let mut request = RunnerRequest::new(MOVE_CPUSET, id);
                request.expected_host = Some(host.into());
                request.placement_move = Some(placement.clone());
                request
            })
            .collect::<Vec<_>>();
        // The tick commits these reservations before sending any move in the batch.
        for id in &plan.borrowers {
            self.changed |= ledger.note_borrower_may_be_on_tests(id);
        }
        self.dispatch.0.insert(
            host.into(),
            Batch {
                model: plan.job.clone(),
                moves,
                remote,
                requests,
            },
        );
        Ok(false)
    }
}

pub(crate) fn thaws<S: crate::Store>(
    coordinator: &mut crate::Manager<S>,
    remotes: &Runners,
    now: u64,
    at: Instant,
    dispatch: &mut Dispatch,
) -> Result<bool> {
    let pool = coordinator.state.pool.as_mut().context("missing pool")?;
    let jobs = &mut coordinator.state.jobs;
    let mut confirmation = Confirmation {
        pending: &mut coordinator.pool_reclaims,
        dispatch,
        deadlines: &mut coordinator.reclaim_deadlines,
        at,
        coverage: &coordinator.coverage,
        remotes,
        applied: Vec::new(),
        changed: false,
    };
    for host in pool.hosts.values_mut() {
        host.ledger.clear_reclaim_notes();
        if !host.available {
            continue;
        }
        if let Some(plan) = host.ledger.thaw_reclaim() {
            if confirmation.confirm(jobs, &host.name, &mut host.ledger, &plan) {
                ensure!(host.ledger.apply_reclaim(&plan), "thaw plan changed");
            }
        }
    }
    coordinator.unsaved |= confirmation.changed;
    let reclaimed = !confirmation.applied.is_empty();
    for plan in confirmation.applied {
        record(jobs, plan, now);
    }
    Ok(reclaimed)
}

pub(crate) fn record(jobs: &mut Jobs, plan: ReclaimPlan, now: u64) {
    for id in plan.borrowers {
        let job = jobs
            .get_mut(&id.to_string())
            .expect("reclaimed borrower exists");
        job.lent_move = Some(crate::model::LentMove {
            at_ms: now,
            cpu_ids: plan.general_cpus.clone(),
        });
        job.lent_growth_pending = None;
        job.direct_lent_launch_cpus = None;
        job.lent_placement_unknown = false;
        job.pool_placement_stale = std::sync::Arc::default();
        if let Some(admitted) = &mut job.admitted {
            admitted.pool_size = u32::try_from(plan.general_cpus.len()).ok();
            admitted.pool_lent = false;
        }
    }
}
