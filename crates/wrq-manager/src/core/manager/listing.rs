//! Builds scoped list and status replies from live or published state.
//! Applies worktree scope, public projections and bounded response sizes.

use super::{
    check_protocol, Job, JobId, Manager, Phase, Progress, Request, Response, Result, Store,
};

pub(super) fn in_scope(job: &Job, request: &Request) -> bool {
    (request.verb != "ls-active"
        || matches!(job.phase, Phase::Queued | Phase::Running | Phase::Stopping))
        && request.id.as_ref().is_none_or(|id| id == &job.id)
        && request.worktree.as_ref().is_none_or(|worktree| {
            worktree == &job.source.worktree
                || job
                    .references
                    .iter()
                    .any(|reference| worktree == &reference.source.worktree)
        })
}

const STATUS_LEVEL_LIMIT: usize = 32;

const STATUS_LEVEL_BYTES: usize = 32 * 1024;

fn bound_status_series(reply: &mut Response) -> Result<()> {
    for job in &mut reply.jobs {
        if let Some(attempt) = &mut job.attempt {
            let mut bytes = 2_usize;
            let mut kept = 0;
            for level in attempt.level_series.iter().rev().take(STATUS_LEVEL_LIMIT) {
                let cost = serde_json::to_vec(level)?.len() + 1;
                if bytes.saturating_add(cost) > STATUS_LEVEL_BYTES {
                    break;
                }
                bytes += cost;
                kept += 1;
            }
            let omitted = attempt.level_series.len() - kept;
            if omitted > 0 {
                attempt.level_series.drain(..omitted);
                reply.truncated = true;
            }
        }
    }
    Ok(())
}

fn order_list_jobs(jobs: &mut Vec<&Job>, request: &Request, reply: &mut Response) {
    if request.bounded_status {
        let mut counts = std::collections::BTreeMap::new();
        for job in jobs.iter() {
            let phase = match job.reported_phase() {
                wrq_runner::Phase::Queued => "queued",
                wrq_runner::Phase::Running => "running",
                wrq_runner::Phase::Stopping => "stopping",
                wrq_runner::Phase::Paused => "paused",
                wrq_runner::Phase::Ended => "ended",
            };
            *counts.entry(phase.to_owned()).or_insert(0) += 1;
        }
        reply.job_counts = Some(counts);
        jobs.sort_by_key(|job| {
            (
                job.phase == wrq_runner::Phase::Ended,
                std::cmp::Reverse(job.ended_ms.unwrap_or(job.submitted_ms)),
                job.id.clone(),
            )
        });
        let active = jobs
            .iter()
            .take_while(|job| job.phase != wrq_runner::Phase::Ended)
            .count();
        jobs.truncate(active.saturating_add(100));
    } else {
        jobs.sort_by_key(|job| {
            (
                job.submitted_in(request.worktree.as_deref()),
                job.id.clone(),
            )
        });
    }
}

fn finish_status(request: &Request, reply: &mut Response) -> Result<()> {
    if request.http_status {
        bound_status_series(reply)?;
    }
    if request.bounded_status {
        // Leave room for the generated response envelope; never discard an active job.
        let mut bytes = serde_json::to_vec(reply)?.len();
        while bytes > 1_000_000
            && reply
                .jobs
                .last()
                .is_some_and(|job| job.phase == wrq_runner::Phase::Ended)
        {
            let job = reply.jobs.pop().expect("last job exists");
            bytes = bytes.saturating_sub(serde_json::to_vec(&job)?.len() + 1);
        }
    }
    Ok(())
}

pub(crate) fn listing_main_service(job: &Job) -> String {
    wrq_core::JobFile::parse_saved(&job.job_file)
        .ok()
        .and_then(|file| file.job(&job.name).ok().cloned())
        .filter(|job| !job.sidecars.is_empty())
        .map_or_else(String::new, |job| job.service)
}

fn listed_public(
    job: &Job,
    request: &Request,
    pool: Option<&wrq_core::Pool>,
    ledger: &wrq_core::Ledger,
) -> Job {
    let mut public = job.public();
    public.original_selection = job.saved_selection();
    public.lent_placement = job.lent_placement(ledger).map(str::to_owned);
    if request.verb == "ls" && request.id.is_some() {
        public.main_service = Some(listing_main_service(job));
    }
    public.host_state = job.host.as_ref().and_then(|host| {
        pool.map_or_else(
            || Some("up".to_owned()),
            |pool| pool.host_state(host).map(|state| state.name().to_owned()),
        )
    });
    if let Some(reference) = job
        .references
        .iter()
        .filter(|reference| request.worktree.as_deref() == Some(reference.source.worktree.as_str()))
        .max_by_key(|reference| reference.submitted_ms.unwrap_or(job.submitted_ms))
    {
        public.source = job.source.with_reference(&reference.source);
        public.name.clone_from(&reference.name);
    }
    public
}

pub(crate) fn snapshot_ls(
    snapshot: &crate::jobs::ListSnapshot,
    request: &Request,
) -> Result<Response> {
    check_protocol(request.version)?;
    let mut jobs: Vec<_> = snapshot
        .client_jobs
        .iter()
        .filter(|job| in_scope(job, request))
        .collect();
    jobs.sort_by_key(|job| {
        (
            job.submitted_in(request.worktree.as_deref()),
            job.id.clone(),
        )
    });
    let mut response = Response {
        version: request.version,
        snapshot_age_ms: Some(snapshot.age_ms()),
        queue_hold: snapshot
            .pool
            .as_ref()
            .map_or_else(|| snapshot.ledger.queue_hold(), wrq_core::Pool::queue_hold)
            .cloned(),
        jobs: jobs
            .into_iter()
            .map(|job| {
                let mut public =
                    listed_public(job, request, snapshot.pool.as_ref(), &snapshot.ledger);
                if request.id.is_some() && job.phase == Phase::Queued {
                    public.progress = Some(snapshot.queued_progress(job));
                }
                public
            })
            .collect(),
        ..Response::default()
    };
    crate::client_waiting::attach(
        &mut response,
        &snapshot.waiting,
        snapshot.pool.as_ref(),
        crate::client_waiting::RESPONSE_LIMIT,
    )?;
    Ok(response)
}

pub(crate) fn snapshot_status(
    snapshot: &crate::jobs::ListSnapshot,
    request: &Request,
    host: &str,
) -> Result<Response> {
    check_protocol(request.version)?;
    let mut reply = Response {
        version: request.version,
        snapshot_age_ms: Some(snapshot.age_ms()),
        queue_hold: snapshot
            .pool
            .as_ref()
            .map_or_else(|| snapshot.ledger.queue_hold(), wrq_core::Pool::queue_hold)
            .cloned(),
        recovering: snapshot.recovering,
        recovery_checked: snapshot.recovery_checked,
        image_reports: crate::model::image_reports(&snapshot.ledger, snapshot.pool.as_ref(), host),
        ..Response::default()
    };
    let ledger = &snapshot.ledger;
    let pool = snapshot.pool.as_ref();
    let mut jobs: Vec<_> = snapshot
        .client_jobs
        .iter()
        .map(AsRef::as_ref)
        .filter(|job| in_scope(job, request))
        .collect();
    order_list_jobs(&mut jobs, request, &mut reply);
    reply.jobs = jobs
        .into_iter()
        .map(|job| {
            let mut public = listed_public(job, request, pool, ledger);
            public.forgejo = snapshot
                .forge_names
                .source(job.forgejo.as_ref(), request.id.is_some());
            let mut progress = if job.phase == Phase::Queued {
                snapshot.queued_progress(job)
            } else {
                Progress::default()
            };
            progress.memory_cap = crate::model::memory_cap_for(ledger, pool, job);
            crate::progress::running_tla_progress(job, ledger, pool, &mut progress);
            public.progress = Some(progress);
            public
        })
        .collect();
    finish_status(request, &mut reply)?;
    crate::client_waiting::attach(
        &mut reply,
        &snapshot.waiting,
        pool,
        crate::client_waiting::RESPONSE_LIMIT,
    )?;
    Ok(reply)
}

impl<S: Store> Manager<S> {
    pub(crate) fn client_waiting(
        &self,
        now: u64,
    ) -> std::collections::BTreeMap<String, Vec<crate::ClientWaiting>> {
        let drain = crate::drain_view::DrainSnapshot::capture(&self.state)
            .map_err(|error| error.to_string());
        crate::client_waiting::capture(
            &self.state,
            self.local_host.as_deref().unwrap_or("local"),
            &drain,
            now,
        )
    }

    /// The reply of `ls`, `ls-active` and `status`: the jobs of the request's scope in order, and
    /// the queue hold; `status` adds each job's progress and the disk the run history uses.
    pub(super) fn list_jobs(&self, request: &Request, reply: &mut Response) -> Result<()> {
        reply.queue_hold = self.state.queue_hold().cloned();
        if request.verb == "status" {
            reply.forgejo_status.clone_from(&self.forgejo_status);
            reply.image_reports = crate::model::image_reports(
                &self.state.ledger,
                self.state.pool.as_ref(),
                self.local_host.as_deref().unwrap_or("local"),
            );
        }
        let mut jobs = self.scoped(request);
        order_list_jobs(&mut jobs, request, reply);
        let waiting = self.state.waiting_ids();
        let disk = if request.verb == "status" {
            Some(self.history_disk()?)
        } else {
            None
        };
        reply.jobs = jobs
            .into_iter()
            .map(|job| self.listed(job, request, &waiting, disk))
            .collect::<Result<_>>()?;
        if matches!(request.verb.as_str(), "ls" | "ls-active") {
            let waiting = self.client_waiting(crate::service::now());
            crate::client_waiting::attach(
                reply,
                &waiting,
                self.state.pool.as_ref(),
                crate::client_waiting::RESPONSE_LIMIT,
            )?;
        }
        finish_status(request, reply)
    }

    /// `job` as `ls` and `status` list it: its host's state, for `status` its progress, and the
    /// name and source it was submitted under from the requesting worktree.
    pub(super) fn listed(
        &self,
        job: &Job,
        request: &Request,
        waiting: &[JobId],
        disk: Option<crate::HistoryDisk>,
    ) -> Result<Job> {
        let mut public = listed_public(job, request, self.state.pool.as_ref(), &self.state.ledger);
        if job.forgejo.is_some() {
            public.forgejo = crate::forge_adapter::ForgeNames::capture(&self.state)
                .source(job.forgejo.as_ref(), request.id.is_some());
        }
        if request.verb == "status" {
            let mut progress = self.progress_of(job, waiting)?;
            progress.history = disk.filter(|_| job.tla.is_some());
            public.progress = Some(progress);
        } else if request.verb == "ls" && request.id.is_some() && job.phase == Phase::Queued {
            let mut progress = self.progress_of(job, waiting)?;
            progress.memory_cap = None;
            progress.waiting_for = progress.waiting_for.map(crate::jobs::bound_waiting_reason);
            public.progress = Some(progress);
        }
        Ok(public)
    }

    pub(super) fn latest_id(&self, request: &Request) -> Option<String> {
        self.scoped(request)
            .into_iter()
            .max_by_key(|job| (job.submitted_in(request.worktree.as_deref()), &job.id))
            .map(|job| job.id.clone())
    }

    pub(super) fn scoped<'a>(&'a self, request: &Request) -> Vec<&'a Job> {
        if let Some(id) = &request.id {
            return self
                .state
                .jobs
                .get(id)
                .filter(|job| in_scope(job, request))
                .into_iter()
                .collect();
        }
        self.state
            .jobs
            .values()
            .filter(|job| in_scope(job, request))
            .collect()
    }
}
