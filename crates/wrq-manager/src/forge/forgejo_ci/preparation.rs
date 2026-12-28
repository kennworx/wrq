//! Resolves runner registrations and writes private one-job configuration files.
//! Admission supplies the CPU ids, source labels and pool quota before container creation.
use crate::forgejo_job::CiJobRequest;
use crate::forgejo_registration::{Format, Registration};
use anyhow::{Context, Result};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

/// Prepare a config without source metadata for existing tests.
#[cfg(test)]
pub(crate) fn prepare(
    request: &CiJobRequest,
    cpu_ids: &[u32],
    network: &str,
    labels: (&str, &str, &str),
) -> Result<Prepared> {
    let mut request = request.clone();
    let registration = resolve_registration(&mut request)?;
    prepare_with_source(
        &request,
        &registration,
        cpu_ids,
        network,
        labels,
        None,
        None,
    )
}

/// Read the registration before making any Docker resources. Only this local request gets the path.
pub(crate) fn resolve_registration(request: &mut CiJobRequest) -> Result<Registration> {
    if let Some(secret) = &request.registration_bytes {
        let text = std::str::from_utf8(&secret.0)
            .map_err(|_error| anyhow::anyhow!("inline Forgejo registration is not valid UTF-8"))?;
        let registration = Registration::parse(text)
            .map_err(|_error| anyhow::anyhow!("cannot parse inline Forgejo registration"))?;
        if registration.format != Format::Connections {
            if let Some(dir) = request.config_file.parent() {
                std::fs::create_dir_all(dir)
                    .context("cannot create the Forgejo config directory")?;
            }
            let path = request.config_file.with_extension("runner");
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&path)
                .context("cannot write inline Forgejo registration")?;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .and_then(|()| file.write_all(&secret.0))
                .context("cannot write inline Forgejo registration")?;
            request.registration_file = path;
        }
        return Ok(registration);
    }
    if let Some(name) = &request.registration_secret {
        let (path, registration) = Registration::read_named(name)?;
        request.registration_file = path;
        return Ok(registration);
    }
    Registration::read(&request.registration_file)
}

/// Write the job's runner config for the CPU ids admission pinned it
/// to, readable by its owner only, before its container is created and the files are copied in.
/// A registration in the connections format is in the config (which then holds its token, and is
/// removed once the container has its copy) and is not copied as `.runner`; a `.runner` one is
/// copied, and its labels go in the config, which has no token then.
pub(crate) fn prepare_with_source(
    request: &CiJobRequest,
    registration: &Registration,
    cpu_ids: &[u32],
    network: &str,
    labels: (&str, &str, &str),
    source: Option<(&crate::ForgejoSource, &str)>,
    pool_quota: Option<u32>,
) -> Result<Prepared> {
    let in_config = registration.format == Format::Connections;
    let cpuset = cpu_ids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let text = request.config(&cpuset, network, labels, Some(registration))?;
    let frozen_source = source.map(|(source, name)| {
        let mut source = source.clone();
        source.workflow_id.clone_from(&request.workflow_id);
        (source, name)
    });
    let text = crate::forgejo_job::with_source_labels(
        &text,
        frozen_source.as_ref().map(|(source, name)| (source, *name)),
    )?;
    let text = if let Some(cpus) = pool_quota {
        let mut config: serde_norway::Value = serde_norway::from_str(&text)?;
        let options = config
            .get_mut("container")
            .and_then(|c| c.get_mut("options"))
            .context("Forgejo config has no container options")?;
        let value = options
            .as_str()
            .context("Forgejo options are not a string")?;
        *options = format!("{value} --cpus {cpus}").into();
        serde_norway::to_string(&config)?
    } else {
        text
    };
    if let Some(dir) = request.config_file.parent() {
        std::fs::create_dir_all(dir).context("cannot create the Forgejo config directory")?;
    }
    // `mode` applies to a new file only; a config left by an earlier start keeps its own.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&request.config_file)
        .context("cannot write the Forgejo one-job config")?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .and_then(|()| file.write_all(text.as_bytes()))
        .context("cannot write the Forgejo one-job config")?;
    Ok(Prepared {
        files: request.files(in_config),
        config_has_token: in_config,
    })
}

/// What [`prepare_with_source`] made ready.
#[derive(Debug)]
pub(crate) struct Prepared {
    /// The local files to copy into the container, as `(source, target)`.
    pub(crate) files: Vec<(std::path::PathBuf, String)>,
    /// Whether the config file holds the runner's token.
    pub(crate) config_has_token: bool,
}
