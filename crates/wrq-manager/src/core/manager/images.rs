//! Reads image inventory and routes image requests to their selected host.
//! Selects the pool runner and verifies its host identity before returning a reply.

use super::{ensure, Context, Manager, Request, Response, Result, Store};

pub(crate) fn image_pool_host<'a>(
    pool: &'a wrq_core::Pool,
    request: &'a Request,
) -> Result<&'a str> {
    let names = || pool.hosts.keys().cloned().collect::<Vec<_>>().join(", ");
    if let Some(host) = request.host.as_deref() {
        ensure!(
            pool.hosts.contains_key(host),
            "unknown host {host}; hosts: {}",
            names()
        );
        Ok(host)
    } else {
        ensure!(pool.hosts.len() == 1, "select a host; hosts: {}", names());
        Ok(pool.hosts.keys().next().context("pool has no host")?)
    }
}

pub(crate) fn check_image_host(
    reply: &crate::runner_transport::RunnerReply,
    expected: &str,
) -> Result<()> {
    let actual = reply
        .host
        .as_deref()
        .context("unsupported: runner did not identify its host")?;
    anyhow::ensure!(
        actual == expected,
        "runner host mismatch: expected {expected}, actual {actual}"
    );
    Ok(())
}

impl<S: Store> Manager<S> {
    /// Read an image inventory on the named pool host's runner.
    pub fn inventory_from_runner(&self, name: &str) -> Result<wrq_runner::ImageInventory> {
        let pool = self
            .state
            .pool
            .as_ref()
            .context("coordinator has no pool")?;
        let host = pool.hosts.get(name).with_context(|| {
            format!(
                "unknown host {name}; hosts: {}",
                pool.hosts.keys().cloned().collect::<Vec<_>>().join(", ")
            )
        })?;
        let client =
            self.runners.get(name).cloned().unwrap_or_else(|| {
                std::sync::Arc::new(crate::runner_transport::Remote::from(host))
            });
        let reply = client.call(&crate::runner_transport::RunnerRequest::new(
            "runner-images-inventory",
            "images",
        ))?;
        check_image_host(&reply, name)?;
        reply
            .image_inventory
            .context("unsupported: runner returned no image inventory")
    }

    pub(super) fn pool_runner_address(&self, request: &Request) -> Result<Response> {
        let host = self
            .state
            .pool
            .as_ref()
            .and_then(|pool| pool.hosts.get(request.id.as_deref()?))
            .context("unknown pool runner")?;
        Ok(Response {
            version: request.version,
            pool_runner_address: Some([host.context.clone(), host.container.clone()]),
            ..Response::default()
        })
    }

    pub(super) fn read_pool_images(
        &self,
        pool: &wrq_core::Pool,
        request: &Request,
    ) -> Result<Response> {
        if request.verb == "images-adopt-host" && request.host.is_none() {
            anyhow::bail!("preview has no host: regenerate the preview with this client");
        }
        let host = image_pool_host(pool, request)?;
        if request.verb == "images-inventory" {
            let inventory = self
                .inventory_from_runner(host)
                .map_err(|error| anyhow::anyhow!("{error}: host {host}"))?;
            let min_age = request.min_age_s.unwrap_or(86_400);
            let mut preview = inventory.preview(min_age, request.dangling);
            preview.host = Some(host.to_owned());
            return Ok(Response {
                version: request.version,
                host: Some(host.to_owned()),
                image_inventory: Some(inventory.render(min_age, request.dangling)),
                adoption_preview: Some(preview),
                ..Response::default()
            });
        }
        if request.verb == "images-plan" {
            let pool_host = pool.hosts.get(host).context("pool host disappeared")?;
            let client = self.runners.get(host).cloned().unwrap_or_else(|| {
                std::sync::Arc::new(crate::runner_transport::Remote::from(pool_host))
            });
            let reply = client
                .call(&crate::runner_transport::RunnerRequest::new(
                    "runner-images-plan",
                    "images",
                ))
                .map_err(|error| anyhow::anyhow!("{error}: host {host}"))?;
            check_image_host(&reply, host)?;
            let plan = reply.image_plan.with_context(|| {
                format!("unsupported: runner does not support image plan: host {host}")
            })?;
            return Ok(Response {
                version: request.version,
                host: Some(host.to_owned()),
                image_plan: Some(plan),
                ..Response::default()
            });
        }
        if request.verb == "images-adopt-host" {
            let ids = request
                .image_ids
                .as_ref()
                .context("adoption requires preview image identities")?;
            let pool_host = pool.hosts.get(host).context("pool host disappeared")?;
            let client = self.runners.get(host).cloned().unwrap_or_else(|| {
                std::sync::Arc::new(crate::runner_transport::Remote::from(pool_host))
            });
            let mut operation = crate::runner_transport::RunnerRequest::new(
                "runner-adopt-unlabelled-host",
                "images",
            );
            operation.expected_host = Some(host.to_owned());
            operation.image_ids.clone_from(ids);
            operation.min_age_s = request.min_age_s.unwrap_or(86_400);
            operation.dangling = request.dangling;
            let reply = client
                .call(&operation)
                .map_err(|error| anyhow::anyhow!("{error}: host {host}"))?;
            check_image_host(&reply, host)?;
            let report = reply.adopt_report.with_context(|| {
                format!(
                    "unsupported: runner does not support unlabelled image adoption: host {host}"
                )
            })?;
            return Ok(Response {
                version: request.version,
                host: Some(host.to_owned()),
                adopt_report: Some(report),
                ..Response::default()
            });
        }
        anyhow::bail!("unsupported: regenerate the preview with this client");
    }

    pub(super) fn read_queue_or_images(&self, request: &Request, now: u64) -> Result<Response> {
        if request.verb == "queue-status" {
            return self.queue_status(request, now);
        }
        if let Some(pool) = &self.state.pool {
            return self.read_pool_images(pool, request);
        }
        if let Some(host) = &request.host {
            let local = self
                .local_host
                .as_deref()
                .context("combined service host is unknown")?;
            anyhow::ensure!(host == local, "unknown host {host}; host: {local}");
        }
        if request.verb == "images-adopt-preview" {
            anyhow::bail!("unsupported: regenerate the preview with this client");
        }
        if request.verb == "images-adopt-host" && request.host.is_none() {
            anyhow::bail!("preview has no host: regenerate the preview with this client");
        }
        let ci = self
            .state
            .ledger
            .config()
            .forges
            .values()
            .flat_map(wrq_core::ForgeConfig::image_names)
            .map(str::to_owned)
            .collect();
        let protected = crate::runner_service::protected_image_names(ci);
        if matches!(
            request.verb.as_str(),
            "images-inventory" | "images-adopt-host"
        ) {
            let min_age = request.min_age_s.unwrap_or(86_400);
            if request.verb == "images-adopt-host" {
                let ids = request
                    .image_ids
                    .as_ref()
                    .context("adoption requires preview image identities")?;
                let report = wrq_runner::adopt_unlabelled(
                    ids,
                    now,
                    min_age.saturating_mul(1000),
                    request.dangling,
                    &self.admission_lock,
                    &protected,
                )?;
                return Ok(Response {
                    version: request.version,
                    adopt_report: Some(report),
                    ..Response::default()
                });
            }
            let inventory = wrq_runner::image_inventory()?;
            return Ok(Response {
                version: request.version,
                host: self.local_host.clone(),
                image_inventory: Some(inventory.render(min_age, request.dangling)),
                adoption_preview: Some(inventory.preview(min_age, request.dangling)),
                ..Response::default()
            });
        }
        Ok(Response {
            version: request.version,
            host: self.local_host.clone(),
            image_plan: Some(wrq_runner::preview_images(
                &crate::switch::running_version(),
                &protected,
            )?),
            ..Response::default()
        })
    }
}
