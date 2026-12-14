//! Operator discovery and stop on one runner, outside the coordinator's poll round.
use crate::{runner_transport, Coordinator, Request, Response, Store};
use anyhow::{ensure, Context, Result};
use std::{os::unix::net::UnixStream, sync::Arc};

#[cfg(test)]
#[path = "tests/image_build_stop_tests.rs"]
mod tests;

pub(crate) const STATUS: &str = "images-build-status";
pub(crate) const STOP: &str = "images-build-stop";
pub(crate) const RUNNER_STATUS: &str = "runner-images-build-status";
pub(crate) const RUNNER_STOP: &str = "runner-images-build-stop";

enum Target {
    Local(Arc<wrq_runner::Runner>),
    Pool(String, Arc<dyn runner_transport::RunnerClient>),
}

impl Target {
    fn select<S: Store>(coordinator: &Coordinator<S>, request: &Request) -> Result<Self> {
        if let Some(pool) = &coordinator.state.pool {
            let name = crate::coordinator::image_pool_host(pool, request)?;
            let host = pool.hosts.get(name).context("pool host disappeared")?;
            let client = coordinator
                .runners
                .get(name)
                .cloned()
                .unwrap_or_else(|| Arc::new(runner_transport::Remote::from(host)));
            return Ok(Self::Pool(name.into(), client));
        }
        ensure!(
            request.host.is_none() || request.host == coordinator.local_host,
            "unknown host: {:?}",
            request.host
        );
        Ok(Self::Local(
            coordinator
                .local_runner
                .clone()
                .context("local runner unavailable")?,
        ))
    }

    fn call(self, key: Option<&str>) -> Result<String> {
        match self {
            Self::Local(runner) => report(&runner, key),
            Self::Pool(host, client) => {
                let mut op = key.map_or_else(
                    || runner_transport::RunnerRequest::new(RUNNER_STATUS, "images"),
                    |key| runner_transport::RunnerRequest::new(RUNNER_STOP, key),
                );
                op.expected_host = Some(host.clone());
                let result = client.call(&op).and_then(|reply| {
                    crate::coordinator::check_image_host(&reply, &host)?;
                    reply
                        .build_report
                        .filter(|report| !report.is_empty())
                        .context("runner did not return an image build report")
                });
                result.map_err(|error| {
                    // A refusal is a verified reply. Transport and validation failures are not.
                    if key.is_some() && !error.is::<runner_transport::RunnerFault>() {
                        anyhow::anyhow!(
                            "image build stop outcome unknown on {host}: {error:#}; not retrying"
                        )
                    } else {
                        anyhow::anyhow!("image build request on {host} not confirmed: {error:#}")
                    }
                })
            }
        }
    }
}

pub(crate) fn report(runner: &wrq_runner::Runner, key: Option<&str>) -> Result<String> {
    let report = match key {
        Some(key) => runner.builds.stop(key)?,
        None => runner.builds.active_report(),
    };
    Ok(format!("{}: {report}", runner.config().host))
}

pub(crate) fn dispatch<S: Store>(
    coordinator: &Coordinator<S>,
    request: &Request,
    socket: UnixStream,
    version: u32,
) {
    let prepare = || {
        crate::coordinator::check_protocol(request.version)?;
        let key = if request.verb == STOP {
            Some(request.id.clone().context("missing image build key")?)
        } else {
            None
        };
        Ok((Target::select(coordinator, request)?, key))
    };
    let operation = prepare();
    let _task = wrq_runner::spawn_named("image-stop", move || {
        let reply = operation
            .and_then(|(target, key)| target.call(key.as_deref()))
            .map(|progress| Response {
                version,
                progress,
                ..Response::default()
            });
        crate::service::write_response(socket, reply, version);
    });
}
