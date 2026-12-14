use crate::{
    image_fence::Fence,
    runner_transport::{RunnerReply, RunnerRequest},
    Coordinator, Request, Response, Store,
};
use anyhow::{ensure, Context, Result};
use std::{fmt::Write as _, io::Write as _, net::Shutdown, os::unix::net::UnixStream, sync::Arc};
use wrq_runner::{ImagePrunePreview, Phase};

pub(crate) const PLAN: &str = "runner-images-base-plan";
pub(crate) const SELECT: &str = "runner-images-base-select";
pub(crate) const APPLY: &str = "runner-images-base-apply";
pub(crate) const ACK: &str = "runner-images-base-ack";
pub(crate) const CLEAR: &str = "runner-images-base-clear";
pub(crate) const CLEAR_INTAKE: &str = "runner-images-base-clear-intake";
pub(crate) const CLEAR_INTAKE_REQUEST: &str = "images-base-clear-intake";
const BATCH_SIZE: usize = 4;

pub(crate) fn runner_verb(verb: &str) -> bool {
    matches!(verb, PLAN | SELECT | APPLY | ACK | CLEAR | CLEAR_INTAKE)
}

pub(crate) fn dispatch<S: Store>(
    coordinator: &mut Coordinator<S>,
    request: &Request,
    mut socket: UnixStream,
) {
    let version = request.version;
    let mut reply = move |result: Result<Response>, partial: ImagePrunePreview| {
        let response = result.unwrap_or_else(|error| Response {
            error: Some(format!("{error:#}")),
            image_plan: (!partial.text.is_empty()).then_some(partial),
            ..crate::service::error_response(&error, wrq_core::PROTOCOL_VERSION)
        });
        let _sent = serde_json::to_writer(&socket, &response);
        let _newline = socket.write_all(b"\n");
        let _closed = socket.shutdown(Shutdown::Both);
    };
    let (host, plan) = match prepare(coordinator, request) {
        Ok(operation) => operation,
        Err(error) => return reply(Err(error), ImagePrunePreview::default()),
    };
    let active = Arc::new(());
    if request.verb != "images-base-clear" {
        coordinator.base_preview = Arc::downgrade(&active);
    }
    if request.verb == "images-base-prune" {
        coordinator.base_prune_apply = Arc::downgrade(&active);
    }
    let _task = wrq_runner::spawn_named("base-prune", move || {
        let mut partial = ImagePrunePreview::default();
        let result = plan(&mut partial);
        drop(active);
        reply(
            result.map(|image_plan| Response {
                version,
                host,
                image_plan: Some(image_plan),
                ..Response::default()
            }),
            partial,
        );
    });
}

type Plan = Box<dyn FnOnce(&mut ImagePrunePreview) -> Result<ImagePrunePreview> + Send>;

fn prepare<S: Store>(
    coordinator: &Coordinator<S>,
    request: &Request,
) -> Result<(Option<String>, Plan)> {
    crate::coordinator::check_protocol(request.version)?;
    let clear_intake = request.verb == CLEAR_INTAKE_REQUEST;
    let clear = clear_intake || request.verb == "images-base-clear";
    let apply = request.verb == "images-base-prune";
    ensure!(
        !apply || coordinator.job_image_apply.strong_count() == 0,
        "job image cleanup is in progress"
    );
    ensure!(
        !apply || coordinator.switching_to.is_none(),
        "runner is switching"
    );
    if clear {
        ensure!(request.host.is_some(), "specify --host to clear a fence");
    }
    if !clear || clear_intake {
        ensure!(
            coordinator.base_preview.strong_count() == 0,
            "another base image operation is in progress"
        );
    }
    if apply || clear {
        crate::coordinator::valid_id(request.id.as_deref().context("missing fence request id")?)?;
        if apply || clear_intake || coordinator.state.pool.is_some() {
            ensure!(
                crate::runner_image_fence::enabled(),
                "base image fence directory unavailable"
            );
        }
    }
    let (host, plan) = target(coordinator, request)?;
    // Model jobs use runner-selected engine images. A declaration only covers Compose's
    // main service: other Compose references and Forgejo workflow images are unknown.
    let live = coordinator.state.jobs.values().find(|job| {
        matches!(job.phase, Phase::Queued | Phase::Running | Phase::Stopping)
            && (job.tla.is_none() || job.is_ci())
    });
    if clear_intake {
        if let Some(job) = live {
            let scope = if coordinator.state.pool.is_some() {
                "; drain opaque jobs across the pool before clearance"
            } else {
                ""
            };
            anyhow::bail!(
                "cannot clear intake: live job {} may still name base image versions{scope}",
                job.id
            );
        }
        ensure!(
            !coordinator.pool_fence.intake_in_progress(),
            "pool image intake is in flight; retry"
        );
    }
    if let Some(job) = live.filter(|_| !clear) {
        ensure!(
            !apply,
            "cannot establish all image references of live job {}; no images removed",
            job.id
        );
        let text = format!("no removal candidates reported: cannot establish all image references of live job {} (Compose or Forgejo workflow)\n", job.id);
        return Ok((
            host,
            Box::new(|_| {
                Ok(ImagePrunePreview {
                    text,
                    ..Default::default()
                })
            }),
        ));
    }
    Ok((host, plan))
}

fn target<S: Store>(
    coordinator: &Coordinator<S>,
    request: &Request,
) -> Result<(Option<String>, Plan)> {
    if let Some(pool) = &coordinator.state.pool {
        let name = crate::coordinator::image_pool_host(pool, request)?.to_owned();
        let host = pool.hosts.get(&name).context("pool host disappeared")?;
        let client = coordinator
            .runners
            .get(&name)
            .cloned()
            .unwrap_or_else(|| Arc::new(crate::runner_transport::Remote::from(host)));
        let (verb, id) = operation(request);
        return Ok((
            Some(name.clone()),
            Box::new(move |partial| {
                run(verb, &id, partial, |mut op| {
                    op.expected_host = Some(name.clone());
                    let reply = client
                        .call(&op)
                        .with_context(|| format!("{} on {name}", op.verb))?;
                    crate::coordinator::check_image_host(&reply, &name)?;
                    Ok(reply)
                })
            }),
        ));
    }
    ensure!(
        request.host.is_none() || request.host == coordinator.local_host,
        "unknown host: {:?}",
        request.host
    );
    let config = coordinator.state.ledger.config();
    let keep = config.image_keep_base_versions;
    let ci = config
        .forges
        .values()
        .flat_map(wrq_core::ForgeConfig::image_names)
        .map(str::to_owned)
        .collect();
    let protected = crate::runner_service::protected_image_names(ci);
    let (verb, id) = operation(request);
    Ok((
        coordinator.local_host.clone(),
        Box::new(move |partial| {
            run(verb, &id, partial, |op| {
                runner_operation(&op, keep, &protected)
            })
        }),
    ))
}

fn operation(request: &Request) -> (&'static str, String) {
    let verb = match request.verb.as_str() {
        "images-base-clear" => CLEAR,
        CLEAR_INTAKE_REQUEST => CLEAR_INTAKE,
        "images-base-prune" => SELECT,
        _ => PLAN,
    };
    (verb, request.id.clone().unwrap_or_else(|| "images".into()))
}

fn run(
    verb: &str,
    id: &str,
    report: &mut ImagePrunePreview,
    call: impl Fn(RunnerRequest) -> Result<RunnerReply>,
) -> Result<ImagePrunePreview> {
    if verb != SELECT {
        return call(RunnerRequest::new(verb, id))?
            .image_plan
            .context("runner did not return a base image report");
    }
    let mut cursor = Vec::new();
    for epoch in 1.. {
        let versions = call(RunnerRequest {
            image_ids: cursor,
            ..RunnerRequest::new(SELECT, id)
        })?
        .image_ids;
        let Some(last) = versions.last() else { break };
        cursor = vec![last.clone()];
        let batch = format!("{id}-{epoch}");
        let operation = |verb| RunnerRequest {
            after: epoch,
            image_ids: versions.clone(),
            ..RunnerRequest::new(verb, &batch)
        };
        let result = call(operation(APPLY))
            .and_then(|r| r.image_plan.context("missing base image removal report"))
            .with_context(|| format!("base image prune fence {batch}"))?;
        let _written = writeln!(report.text, "base image prune fence {batch}");
        report.text.push_str(&result.text);
        report.keep += result.keep;
        report.bytes = report.bytes.saturating_add(result.bytes);
        call(operation(ACK))
            .with_context(|| format!("could not acknowledge base image prune fence {batch}"))?;
        if versions.len() < BATCH_SIZE {
            break;
        }
    }
    if report.text.is_empty() {
        report.text = "no base image removal candidates\n".into();
    }
    Ok(std::mem::take(report))
}

pub(crate) fn select_page(sorted: Vec<String>, after: Option<&String>) -> Vec<String> {
    sorted
        .into_iter()
        .filter(|tag| after.is_none_or(|after| tag > after))
        .take(BATCH_SIZE)
        .collect()
}

pub(crate) fn runner_operation(
    request: &RunnerRequest,
    keep: usize,
    protected: &[String],
) -> Result<RunnerReply> {
    let mut reply = RunnerReply::default();
    let id = &request.id;
    let versions = &request.image_ids;
    match request.verb.as_str() {
        PLAN => reply.image_plan = Some(wrq_runner::preview_base_images(keep, protected)?),
        SELECT => {
            Fence::lock()?.check_intake()?;
            reply.image_ids = select_page(
                wrq_runner::base_image_versions(keep, protected)?,
                versions.first(),
            );
        }
        APPLY => {
            ensure!(
                !versions.is_empty() && versions.len() <= BATCH_SIZE && request.after > 0,
                "invalid base image batch"
            );
            reply.image_plan = Some(Fence::lock()?.prune(id, request.after, versions, || {
                Ok(wrq_runner::remove_base_image_versions(
                    keep, protected, versions,
                )?)
            })?);
        }
        ACK => Fence::lock()?.acknowledge(id, request.after, versions)?,
        CLEAR_INTAKE => reply.image_plan = Some(Fence::lock()?.clear_intake(id, None)?),
        _ => reply.image_plan = Some(Fence::lock()?.clear(id)?),
    }
    Ok(reply)
}
