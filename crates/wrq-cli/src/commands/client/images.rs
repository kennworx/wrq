//! Image build, retention previews and unlabelled adoption commands.
//! Requests and approval files retain the existing transport and rendering behavior.

use super::{
    fs, transport, Context, ImageBuildCommand, ImagesCommand, Path, Request, Result, Write,
};

fn image_build(
    command: &ImageBuildCommand,
    target: &str,
    host: Option<&str>,
    out: &mut impl Write,
) -> Result<u8> {
    let mut request = match command {
        ImageBuildCommand::Status => Request::new("images-build-status"),
        ImageBuildCommand::Stop { key } => {
            let mut request = Request::new("images-build-stop");
            request.id = Some(key.clone());
            request
        }
    };
    request.host = host.map(str::to_owned);
    writeln!(out, "{}", transport::image_build(&request, target)?)?;
    Ok(0)
}

fn clean_job_images(
    yes: bool,
    engine_quiescent: bool,
    min_age: Option<u64>,
    out: &mut impl Write,
) -> Result<u8> {
    let mut request = Request::new(if yes && engine_quiescent {
        "images-apply-job-clean"
    } else {
        "images-clean-job"
    });
    request.engine_quiescent = engine_quiescent;
    request.min_age_s = min_age;
    images_prune_with(false, false, out, || transport::image_cleanup(&request))
}

pub(super) fn execute_images(command: &ImagesCommand, out: &mut impl Write) -> Result<u8> {
    match command {
        ImagesCommand::Build {
            target,
            host,
            command,
        } => image_build(command, target, host.as_deref(), out),
        ImagesCommand::CleanJobImages {
            yes,
            engine_quiescent,
            min_age,
        } => clean_job_images(*yes, *engine_quiescent, *min_age, out),
        ImagesCommand::Prune {
            yes,
            json,
            host,
            adopt_unlabelled,
            base_images,
            min_age,
            dangling,
            preview_file,
            from_preview,
            clear_fence,
            clear_intake,
            ..
        } => {
            if let Some(id) = clear_intake.as_ref().or(clear_fence.as_ref()) {
                let mut request = Request::new(if clear_intake.is_some() {
                    "images-base-clear-intake"
                } else {
                    "images-base-clear"
                });
                request.host.clone_from(host);
                request.id = Some(id.clone());
                images_prune_with(false, *json, out, || transport::image_preview(&request))
            } else if *adopt_unlabelled {
                adoption_files(
                    *yes,
                    *json,
                    *min_age,
                    *dangling,
                    host.as_deref(),
                    preview_file.as_deref(),
                    from_preview.as_deref(),
                    out,
                )
            } else if *base_images {
                let mut request = Request::new(if *yes {
                    "images-base-prune"
                } else {
                    "images-base-plan"
                });
                request.host.clone_from(host);
                if *yes {
                    let id = uuid::Uuid::new_v4().simple().to_string();
                    eprintln!("wrq: base image prune request {id} (fence IDs: {id}-1, {id}-2, …)");
                    request.id = Some(id);
                }
                images_prune_with(false, *json, out, || transport::image_preview(&request))
            } else {
                images_prune(*yes, *json, host.as_deref(), out)
            }
        }
    }
}

fn adoption_files(
    yes: bool,
    json: bool,
    min_age_s: u64,
    dangling: bool,
    host: Option<&str>,
    preview_file: Option<&Path>,
    from_preview: Option<&Path>,
    out: &mut impl Write,
) -> Result<u8> {
    use std::os::unix::fs::OpenOptionsExt;
    let (ids, preview_host) = if yes {
        let path = from_preview.context("--yes requires --from-preview")?;
        let preview: wrq_runner::AdoptionPreview =
            serde_json::from_reader(fs::File::open(path).context("cannot open preview file")?)
                .context("malformed preview file")?;
        let preview_host = preview
            .host
            .as_deref()
            .context("preview has no host: regenerate the preview with this client")?;
        if let Some(host) = host {
            anyhow::ensure!(
                preview_host == host,
                "preview host {preview_host} differs from --host {host}"
            );
        }
        anyhow::ensure!(
            preview.min_age_s == min_age_s && preview.dangling == dangling,
            "preview policy differs from the supplied flags"
        );
        anyhow::ensure!(
            preview.images.iter().all(|image| !image.id.is_empty()
                && !image.names.is_empty()
                && image.names.iter().all(|name| !name.is_empty())),
            "malformed preview file"
        );
        (
            Some(preview.images.into_iter().map(|image| image.id).collect()),
            preview.host,
        )
    } else {
        (None, None)
    };
    adoption_with(yes, json, min_age_s, dangling, out, |request| {
        let mut request = Request::new(&request.verb);
        request.min_age_s = Some(min_age_s);
        request.dangling = dangling;
        request.image_ids = ids;
        request.host = preview_host.or_else(|| host.map(str::to_owned));
        let mut response = transport::call(&request)?;
        if let Some(path) = preview_file {
            let mut preview = response
                .adoption_preview
                .take()
                .context("unsupported: runner does not support preview files")?;
            preview.host = response.host.clone();
            let file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .context("cannot create preview file")?;
            serde_json::to_writer(file, &preview).context("cannot write preview file")?;
        }
        Ok(response)
    })
}

pub(crate) fn adoption_with(
    yes: bool,
    json: bool,
    min_age_s: u64,
    dangling: bool,
    out: &mut impl Write,
    call: impl FnOnce(&Request) -> Result<wrq_manager::Response>,
) -> Result<u8> {
    let mut request = Request::new(if yes {
        "images-adopt-host"
    } else {
        "images-inventory"
    });
    request.min_age_s = Some(min_age_s);
    request.dangling = dangling;
    let reply = call(&request).map_err(|error| {
        if error
            .to_string()
            .contains("unknown vm verb images-adopt-host")
        {
            anyhow::anyhow!("unsupported: runner does not support unlabelled image adoption")
        } else {
            error
        }
    })?;
    if yes {
        let report = reply
            .adopt_report
            .context("unsupported: runner does not support unlabelled image adoption")?;
        if json {
            writeln!(out, "{}", serde_json::to_string(&report)?)?;
        } else {
            for id in &report.removed {
                writeln!(out, "removed {id}")?;
            }
            for (id, reason) in &report.skipped {
                writeln!(out, "skipped {id}: {reason}")?;
            }
            for (id, reason) in &report.failed {
                writeln!(out, "failed {id}: {reason}")?;
            }
        }
        Ok(u8::from(!report.failed.is_empty()))
    } else {
        let inventory = reply
            .image_inventory
            .context("runner returned no image inventory")?;
        if json {
            writeln!(out, "{}", serde_json::to_string(&inventory)?)?;
        } else {
            write!(out, "{inventory}")?;
        }
        Ok(0)
    }
}

fn images_prune(yes: bool, json: bool, host: Option<&str>, out: &mut impl Write) -> Result<u8> {
    images_prune_inventory_with(
        yes,
        json,
        out,
        || {
            let mut request = Request::new("images-plan");
            request.host = host.map(str::to_owned);
            transport::call(&request)
        },
        || {
            let mut request = Request::new("images-inventory");
            request.host = host.map(str::to_owned);
            transport::call(&request)
        },
    )
}

pub(crate) fn images_prune_inventory_with(
    yes: bool,
    json: bool,
    out: &mut impl Write,
    managed: impl FnOnce() -> Result<wrq_manager::Response>,
    inventory: impl FnOnce() -> Result<wrq_manager::Response>,
) -> Result<u8> {
    let mut text = Vec::new();
    let code = images_prune_with(yes, json, &mut text, managed)?;
    if yes {
        return Ok(code);
    }
    let inventory = inventory()?
        .image_inventory
        .context("runner returned no image inventory")?;
    if json {
        let managed: Option<serde_json::Value> = if text.is_empty() {
            None
        } else {
            Some(serde_json::from_slice(&text)?)
        };
        writeln!(
            out,
            "{}",
            serde_json::json!({"managed": managed, "inventory": inventory})
        )?;
    } else {
        out.write_all(&text)?;
        write!(out, "{inventory}")?;
    }
    Ok(code)
}

pub(crate) fn images_prune_with(
    yes: bool,
    json: bool,
    out: &mut impl Write,
    call: impl FnOnce() -> Result<wrq_manager::Response>,
) -> Result<u8> {
    if yes {
        eprintln!("error: image pruning is not available yet");
        return Ok(2);
    }
    let reply = match call() {
        Err(error)
            if error
                .downcast_ref::<transport::RemoteFault>()
                .is_some_and(|fault| {
                    fault
                        .message
                        .starts_with("error: image retention metadata is not recorded yet")
                }) =>
        {
            eprintln!("{error}");
            return Ok(2);
        }
        result => result?,
    };
    let plan = reply.image_plan.context("runner returned no image plan")?;
    if json {
        writeln!(out, "{}", serde_json::to_string(&plan)?)?;
    } else {
        write!(out, "{}", plan.text)?;
    }
    if let Some(error) = reply.error {
        eprintln!("wrq: {error}");
    }
    Ok(reply.code)
}
