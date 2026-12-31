//! Resolves runner registrations and writes private one-job configuration files.
//! Admission supplies the CPU ids, source labels and pool quota before container creation.
use crate::forgejo_job::CiJobRequest;
use crate::forgejo_registration::{Format, Registration};
use anyhow::{Context, Result};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Prepare a config without source metadata for existing tests.
#[cfg(test)]
pub(crate) fn prepare(
    request: &CiJobRequest,
    cpu_ids: &[u32],
    network: &str,
    labels: (&str, &str, &str),
) -> Result<Prepared> {
    let mut request = request.clone();
    let registration = resolve_registration(&mut request, Path::new(""))?;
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
pub(crate) fn resolve_registration(
    request: &mut CiJobRequest,
    tree: &Path,
) -> Result<Registration> {
    if let Some((path, text)) = request.read_registration_snapshot(tree)? {
        let registration =
            Registration::parse_for_start(&text, "the Forgejo registration snapshot")?;
        request.registration_file = path;
        return Ok(registration);
    }
    if let Some(secret) = &request.registration_bytes {
        let text = std::str::from_utf8(&secret.0)
            .map_err(|_error| anyhow::anyhow!("inline Forgejo registration is not valid UTF-8"))?;
        let registration = Registration::parse_for_start(text, "inline Forgejo registration")?;
        if registration.format != Format::Connections {
            // The start guard must only unlink a file owned by this launch.
            let file = private_file_for_launch(&request.config_file, &secret.0)?;
            request.registration_file = file
                .into_temp_path()
                .keep()
                .map_err(|error| error.error)
                .context("cannot write inline Forgejo registration")?;
        }
        return Ok(registration);
    }
    if let Some(name) = &request.registration_secret {
        let (path, registration) = Registration::read_named(name)?;
        request.registration_file = path;
        return Ok(registration);
    }
    let text = Registration::read_text(&request.registration_file)?;
    Registration::parse_for_start(&text, "the Forgejo registration file")
}

/// Stage private bytes in a fresh inode so a failed write leaves no partial credential.
fn private_file_for_launch(config: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let dir = config
        .parent()
        .context("missing Forgejo config directory")?;
    std::fs::create_dir_all(dir).context("cannot create the Forgejo config directory")?;
    let mut file =
        tempfile::NamedTempFile::new_in(dir).context("cannot create a private Forgejo file")?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)
        .context("cannot write a private Forgejo file")?;
    Ok(file)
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
    private_file_for_launch(&request.config_file, text.as_bytes())?
        .persist(&request.config_file)
        .map_err(|error| error.error)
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
