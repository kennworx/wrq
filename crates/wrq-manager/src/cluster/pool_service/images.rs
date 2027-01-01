//! Refreshes remote image preparation and reservation state.
//! Probes selected runners and clears readiness when host contact changes.

use super::{
    fs, thread, Context, Duration, Engine, JoinHandle, Manager, Result, RunnerRequest, Runners,
    Store, UnixMillis, STANDARD,
};

pub(crate) fn image_probe(
    remotes: &Runners,
    host: Option<&str>,
    job: &crate::Job,
    images: Option<wrq_runner::PreparedImages>,
    cursors: crate::build_log::Cursors,
    reservation: Option<String>,
) -> JoinHandle<Result<crate::image_admission::Probe>> {
    use crate::image_admission::Check;
    let remote = host.and_then(|host| remotes.get(host)).cloned();
    let mut request = RunnerRequest::new("runner-image-check", &job.attempt_id());
    request.bind_image_reservation(reservation);
    request.expected_host = host.map(str::to_owned);
    request.images = images;
    request.build_cursors = cursors;
    let tree = job.tree.clone();
    if request.images.is_none() {
        let mut execution = job.clone();
        execution.lease = None;
        crate::forge::bootstrap::strip(&mut execution);
        // B1 requires both IDs to match for image checks. Keep the claim and
        // project keyed by the attempt, without changing the coordinator's job ID.
        execution.id.clone_from(&request.id);
        request.job = Some(execution);
    }
    wrq_runner::spawn_named("pool-prepare", move || {
        if request.images.is_none() {
            request.archive = Some(STANDARD.encode(fs::read(tree.with_extension("tar.gz"))?));
        } else {
            thread::sleep(Duration::from_millis(250));
        }
        let result = remote.context("missing image build runner")?.call(&request);
        if !crate::pool_contact::replied(
            request.expected_host.as_deref().unwrap_or_default(),
            &result,
        ) {
            return Ok((Check::Miss(request.images), Vec::new(), None));
        }
        let reply = result?;
        let mut check = reply
            .image_check
            .context("runner omitted image readiness")?;
        if let Check::Ready(images) = &mut check {
            images.prepared_by = reply.instance.filter(|_| !images.keys.is_empty());
        }
        Ok((check, reply.build_records, reply.build_retention_age_secs))
    })
}

pub(super) fn refresh_images<S: Store>(
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    now: UnixMillis,
) -> Result<bool> {
    let binding = coordinator.pool_fence.bindings();
    crate::image_admission::refresh(
        coordinator,
        |host, job, images, cursors| {
            let token = host.and_then(|host| binding(&job.attempt_id(), host));
            image_probe(remotes, host, job, Some(images), cursors, token)
        },
        now.as_millis(),
    )?;
    coordinator.contact_tick_at(now)?;
    let pool = coordinator.state.pool.as_mut().context("missing pool")?;
    let released = pool.release_ineligible_image_pins();
    let unavailable_hosts: Vec<String> = pool
        .hosts
        .keys()
        .filter(|name| {
            !pool
                .host_state(name)
                .is_some_and(wrq_core::HostState::is_up)
                || pool.is_draining(name)
        })
        .cloned()
        .collect();
    if !released.is_empty() {
        coordinator.unsaved = true;
        coordinator.urgent_unsaved = true;
    }
    let mut cleared_ids = Vec::new();
    for host in &unavailable_hosts {
        cleared_ids.extend(coordinator.image_checks.release_host(host));
    }
    cleared_ids.extend(
        coordinator
            .image_checks
            .release_ineligible_probes(|id, host| {
                pool.host_accepts_waiting(host, &wrq_core::JobId::new(id))
            }),
    );
    clear_image_waits(coordinator, &released, cleared_ids);
    Ok(!released.is_empty())
}

pub(super) fn clear_host_image_checks<S: Store>(
    coordinator: &mut Manager<S>,
    host: &str,
    released: &[wrq_core::JobId],
) {
    let cleared = coordinator.image_checks.release_host(host);
    clear_image_waits(coordinator, released, cleared);
}

fn clear_image_waits<S: Store>(
    coordinator: &mut Manager<S>,
    released: &[wrq_core::JobId],
    cleared: Vec<String>,
) {
    for id in released {
        let key = id.to_string();
        coordinator.image_checks.release_placement(&key);
        if let Some(job) = coordinator.state.jobs.get_mut(&key) {
            job.sync_queued_host(coordinator.state.pool.as_ref(), id);
            job.progress = None;
        }
    }
    for id in cleared {
        if let Some(job) = coordinator
            .state
            .jobs
            .get_mut(&id)
            .filter(|job| job.phase == wrq_runner::Phase::Queued)
        {
            job.progress = None;
        }
    }
}

#[cfg(test)]
pub(crate) fn refresh_reservations(
    pool: &mut wrq_core::Pool,
    jobs: &crate::jobs::Jobs,
    checks: &crate::image_admission::Checks,
    eligible: impl Fn(&wrq_core::JobId, &str) -> bool,
    now: u64,
) -> bool {
    refresh_reservations_at(pool, jobs, checks, eligible, UnixMillis::from_millis(now))
}

pub(super) fn refresh_reservations_at(
    pool: &mut wrq_core::Pool,
    jobs: &crate::jobs::Jobs,
    checks: &crate::image_admission::Checks,
    eligible: impl Fn(&wrq_core::JobId, &str) -> bool,
    now: UnixMillis,
) -> bool {
    pool.refresh_reservation_ages(
        now.as_millis(),
        eligible,
        |id, _| checks.cpu_queue_age_start(jobs.get(&id.to_string())?),
        |id, host| checks.ready_queue_age_start_on(jobs.get(&id.to_string())?, Some(host)),
    )
}
