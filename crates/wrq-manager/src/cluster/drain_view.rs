//! What a restart waits for while the queue is held: the running jobs, each with the time left
//! against its cap, and when the hosts are idle at the latest. The service's own drain on a stop
//! is [`crate::drain`]; this is the owner's view of the wait.
use crate::{jobs::ListSnapshot, Job, Request, Response, State};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};
use wrq_core::UnixMillis;
use wrq_runner::Phase;

/// A running job against its time cap, in seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrainJob {
    /// The job id.
    pub id: String,
    /// The job's name in its job file.
    pub name: String,
    /// The host it runs on.
    pub host: String,
    /// How long it has run: a model check counts its earlier attempts too. The job page's figure
    /// for a model check is never behind the latest level it recorded, so it may be a little ahead.
    pub running_s: u64,
    /// The cap it ends at: a container job's declared timeout (a runner's own cap may be
    /// shorter), a model check's time cap.
    pub cap_s: u64,
    /// The cap less the running time; zero when it is past it.
    pub left_s: u64,
}

/// The running jobs, the one with the most time left first, and the longest time left: the hosts are
/// idle within that, unless a job ends sooner, which is usual.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrainView {
    /// The running jobs; frozen ones do not run and are not here.
    pub jobs: Vec<DrainJob>,
    /// The most any running job has left; zero when none runs.
    pub idle_in_s: u64,
}

/// Compose the socket queue status from the published jobs and host configuration.
pub(crate) fn queue_status_from_snapshot(
    snapshot: &ListSnapshot,
    request: &Request,
    now: u64,
) -> Result<Response> {
    // The ledger and pool are cloned per read; the later socket-ls cut measures snapshot cost.
    let state = State {
        duration_history: crate::duration_history::DurationHistory::default(),
        pool: snapshot.pool.clone(),
        ledger: snapshot.ledger.clone(),
        jobs: crate::jobs::Jobs::default(),
        ci_handles: BTreeMap::default(),
        enrolled_hosts: Default::default(),
        elastic_targets: Vec::new(),
        peer_queues: Vec::new(),
        peer_executor: Default::default(),
        peer_owner: Default::default(),
        legacy_ci: crate::forge_adapter::LegacyCi::Unassigned,
        history: None,
        service_waits: Default::default(),
    };
    Ok(Response {
        version: request.version,
        queue_hold: state.queue_hold().cloned(),
        progress: crate::deploy_hold::note(
            state.queue_hold(),
            state.ledger.deploy_hold_limit_minutes,
            now,
        ),
        drain: Some(state.drain_jobs(
            snapshot.client_jobs.iter().map(AsRef::as_ref),
            UnixMillis::from_millis(now),
        )?),
        head_waiting: snapshot.head_waiting.clone(),
        head_memory_split: snapshot.head_memory_split,
        elastic_targets: snapshot.elastic_targets.clone(),
        ..Response::default()
    })
}

/// The immutable inputs needed to refresh a published drain view without the coordinator loop.
#[derive(Clone)]
pub(crate) struct DrainSnapshot(
    Vec<(
        DrainJob,
        Duration,
        UnixMillis,
        Option<wrq_runner::FreezeTime>,
    )>,
);

impl DrainSnapshot {
    pub(crate) fn capture(state: &State) -> Result<Self> {
        let view = state.drain_view(0)?;
        let jobs = view
            .jobs
            .into_iter()
            .map(|job| {
                let source = state
                    .jobs
                    .get(&job.id)
                    .expect("drain jobs exist in the state");
                let attempt = source.attempt.as_ref().expect("drain jobs have attempts");
                (
                    job,
                    Duration::from_millis(source.prior_running_ms),
                    UnixMillis::from_millis(attempt.started_ms),
                    attempt.overload_freeze.clone(),
                )
            })
            .collect();
        Ok(Self(jobs))
    }

    /// Build holder timing once from the published drain and bounded recent container history.
    pub(crate) fn estimate_timings(
        &self,
        now: UnixMillis,
        history: &crate::duration_history::DurationHistory,
    ) -> Vec<wrq_core::EstimateTiming> {
        self.at(now)
            .jobs
            .into_iter()
            .map(|job| {
                let durations_secs = if job.name.is_empty() {
                    Vec::new()
                } else {
                    history
                        .recent_durations(&job.name)
                        .iter()
                        .map(std::time::Duration::as_secs)
                        .collect()
                };
                wrq_core::EstimateTiming {
                    id: wrq_core::JobId::new(&job.id),
                    name: job.name,
                    elapsed_secs: job.running_s,
                    cap_secs: (job.cap_s > 0).then_some(job.cap_s),
                    durations_secs,
                }
            })
            .collect()
    }

    pub(crate) fn at(&self, now: UnixMillis) -> DrainView {
        let mut jobs: Vec<_> = self
            .0
            .iter()
            .map(|(job, prior, started, freeze)| {
                let mut job = job.clone();
                job.running_s = running_time(*prior, *started, now, freeze.as_ref()).as_secs();
                job.left_s = job.cap_s.saturating_sub(job.running_s);
                job
            })
            .collect();
        jobs.sort_by(|a, b| b.left_s.cmp(&a.left_s).then_with(|| a.id.cmp(&b.id)));
        let idle_in_s = idle_bound(&jobs);
        DrainView { jobs, idle_in_s }
    }
}

fn running_time(
    prior: Duration,
    started: UnixMillis,
    now: UnixMillis,
    freeze: Option<&wrq_runner::FreezeTime>,
) -> Duration {
    let frozen = Duration::from_millis(freeze.map_or(0, |f| f.elapsed_ms(now.as_millis())));
    prior
        .saturating_add(now.saturating_duration_since(started))
        .min(Duration::from_millis(u64::MAX))
        .saturating_sub(frozen)
}

fn idle_bound(jobs: &[DrainJob]) -> u64 {
    jobs.first()
        .filter(|_| jobs.iter().all(|job| job.cap_s != 0))
        .map_or(0, |job| job.left_s)
}

impl State {
    /// The drain view at `now`, in Unix milliseconds.
    pub(crate) fn drain_view(&self, now: u64) -> Result<DrainView> {
        self.drain_jobs(self.jobs.values(), UnixMillis::from_millis(now))
    }

    fn drain_jobs<'a>(
        &self,
        input: impl Iterator<Item = &'a Job>,
        now: UnixMillis,
    ) -> Result<DrainView> {
        let mut jobs = Vec::new();
        for job in input.filter(|job| {
            !job.frozen
                || job.tla.is_none() && job.admitted.as_ref().is_some_and(|a| a.pool_size.is_some())
        }) {
            if let (true, Some(attempt)) = (
                matches!(job.phase, Phase::Running | Phase::Stopping),
                &job.attempt,
            ) {
                let running_s = running_time(
                    Duration::from_millis(job.prior_running_ms),
                    UnixMillis::from_millis(attempt.started_ms),
                    now,
                    attempt.overload_freeze.as_ref(),
                )
                .as_secs();
                let cap_s = self.cap_s(job, &attempt.host)?;
                jobs.push(DrainJob {
                    id: job.id.clone(),
                    name: job.name.clone(),
                    host: attempt.host.clone(),
                    running_s,
                    cap_s,
                    left_s: cap_s.saturating_sub(running_s),
                });
            }
        }
        jobs.sort_by(|a, b| b.left_s.cmp(&a.left_s).then_with(|| a.id.cmp(&b.id)));
        let idle_in_s = idle_bound(&jobs);
        Ok(DrainView { jobs, idle_in_s })
    }

    /// The time cap of a running job, as the job page shows it.
    fn cap_s(&self, job: &Job, host: &str) -> Result<u64> {
        if job.attempt.as_ref().and_then(|attempt| attempt.timeout_ms) == Some(u64::MAX) {
            return Ok(0);
        }
        if job.tla.is_none() {
            return Ok(wrq_core::JobFile::parse_saved(&job.job_file)?
                .job(&job.name)?
                .timeout
                .as_secs());
        }
        let record = crate::http_views::job(self, job, host, true)?;
        Ok(record
            .pointer("/tla/cap_s")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0))
    }
}
