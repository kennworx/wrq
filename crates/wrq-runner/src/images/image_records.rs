//! Durable image identities captured at the start of a version.
use crate::{
    docker::{Docker, Local},
    image_prune::NeededImages,
    runner::{Error, Result},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::mpsc::Sender,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize)]
struct Record {
    #[serde(default)]
    format: u32,
    #[serde(default)]
    expected: Vec<String>,
    version: String,
    recorded_at: u64,
    needed: BTreeMap<String, Option<String>>,
}

fn path(root: &Path, version: &str) -> Result<PathBuf> {
    if !wrq_core::is_runner_version(version) {
        return Err(Error::Invalid("invalid image record version".into()));
    }
    Ok(root.join("versions").join(format!("{version}.json")))
}

/// A candidate launcher container ID verified against the process's runtime evidence.
#[derive(Debug)]
pub struct LauncherIdentity(Option<String>);

impl LauncherIdentity {
    /// Derive the identity from the local process's cgroup and mount information.
    #[must_use]
    pub fn local() -> Self {
        Self::from_evidence(
            std::env::var("HOSTNAME").ok().as_deref(),
            fs::read_to_string("/proc/self/cgroup").ok().as_deref(),
            fs::read_to_string("/proc/self/mountinfo").ok().as_deref(),
        )
    }

    /// Validate a hostname against trusted runtime cgroup or mount information.
    #[must_use]
    pub fn from_evidence(id: Option<&str>, cgroup: Option<&str>, mountinfo: Option<&str>) -> Self {
        Self(
            id.filter(|id| (12..=64).contains(&id.len()) && self_id_matches(id, cgroup, mountinfo))
                .map(str::to_owned),
        )
    }
}

/// Record image names and their resolved ids once for this version.
pub fn record_images(
    root: &Path,
    version: &str,
    names: &[String],
    batch: NonZeroUsize,
    progress: Option<Sender<(usize, usize)>>,
    identity: &LauncherIdentity,
) -> Result<()> {
    crate::docker::with_inventory_batch(batch, || {
        crate::docker::with_inventory_progress(progress, || {
            record_with_launcher(&Local, root, version, names, identity)
        })
    })
}

#[cfg(test)]
pub(crate) fn record_with(
    docker: &impl Docker,
    root: &Path,
    version: &str,
    names: &[String],
) -> Result<()> {
    record_with_identity(docker, root, version, names, None, None, None)
}

#[cfg(test)]
pub(crate) fn record_with_identity(
    docker: &impl Docker,
    root: &Path,
    version: &str,
    names: &[String],
    container_id: Option<&str>,
    cgroup: Option<&str>,
    mountinfo: Option<&str>,
) -> Result<()> {
    record_with_launcher(
        docker,
        root,
        version,
        names,
        &LauncherIdentity::from_evidence(container_id, cgroup, mountinfo),
    )
}

fn record_with_launcher(
    docker: &impl Docker,
    root: &Path,
    version: &str,
    names: &[String],
    identity: &LauncherIdentity,
) -> Result<()> {
    let target = path(root, version)?;
    if target.exists() {
        return expected_for_version(root, version).map(|_| ());
    }
    let images = docker.list_images()?;
    let mut needed: BTreeMap<String, Option<String>> = names
        .iter()
        .map(|name| {
            let id = images
                .iter()
                .find(|image| {
                    image.repo_tags.iter().any(|tag| {
                        tag == name || tag.strip_prefix("localhost/") == Some(name.as_str())
                    })
                })
                .map(|image| image.id.clone());
            (name.clone(), id)
        })
        .collect();
    let launcher = if let Some(id) = identity.0.as_deref() {
        let inspected = docker.inspect("container", id)?;
        inspected
            .pointer("/0/Id")
            .and_then(serde_json::Value::as_str)
            .filter(|full_id| full_id.starts_with(id))
            .and_then(|_| {
                inspected
                    .pointer("/0/Image")
                    .and_then(serde_json::Value::as_str)
            })
            .map(str::to_owned)
    } else {
        None
    };
    needed.insert("wrq-launcher".into(), launcher);
    let record = Record {
        format: 2,
        expected: names.to_vec(),
        version: version.into(),
        recorded_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX),
        needed,
    };
    validate_record(&record, names)?;
    let dir = target.parent().expect("record has parent");
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, &record)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(&target) {
        Ok(_) => fs::File::open(dir)?.sync_all()?,
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.error.into()),
    }
    Ok(())
}

// Only a full runtime ID in the current cgroup or the runtime's hostname mount is evidence.
// An unavailable or namespace-hidden identity is not evidence that HOSTNAME is correct.
pub(crate) fn self_id_matches(
    hostname: &str,
    cgroup: Option<&str>,
    mountinfo: Option<&str>,
) -> bool {
    let valid = |id: &str| {
        id.len() == 64
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let cgroups = cgroup.into_iter().flat_map(str::lines).filter_map(|line| {
        let path = line.split_once(':')?.1.split_once(':')?.1;
        let leaf = path.rsplit('/').next()?;
        let id = leaf
            .strip_prefix("docker-")
            .or_else(|| leaf.strip_prefix("libpod-"))
            .and_then(|s| s.strip_suffix(".scope"))
            .or_else(|| path.strip_prefix("/docker/").filter(|s| !s.contains('/')))?;
        valid(id).then_some(id)
    });
    let mounts = mountinfo
        .into_iter()
        .flat_map(str::lines)
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let root = fields.nth(3)?;
            if fields.next()? != "/etc/hostname" {
                return None;
            }
            let parts: Vec<_> = root.split('/').collect();
            let id = match parts.as_slice() {
                [.., "containers", id, "hostname"]
                | [.., "overlay-containers", id, "userdata", "hostname"] => *id,
                _ => return None,
            };
            valid(id).then_some(id)
        });
    let mut ids = cgroups.chain(mounts).peekable();
    ids.peek().is_some() && ids.all(|id| id.starts_with(hostname))
}

fn canonical_image_id(id: &str) -> bool {
    id.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Return the authoritative names of a usable version record.
pub fn expected_for_version(root: &Path, version: &str) -> Result<Vec<String>> {
    let record: Record = serde_json::from_slice(&fs::read(path(root, version)?)?)?;
    if record.version != version || record.format != 2 {
        return Err(Error::Invalid(format!(
            "image record for {version} has an unsupported format"
        )));
    }
    validate_record(&record, &record.expected)?;
    Ok(record.expected)
}

/// List versions whose records contain usable authoritative identities.
pub fn recorded_versions(root: &Path) -> Result<BTreeSet<String>> {
    let entries = match fs::read_dir(root.join("versions")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error.into()),
    };
    let mut versions = BTreeSet::new();
    for entry in entries {
        let entry = entry?;
        let file = entry.file_name();
        let Some(version) = file.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        if expected_for_version(root, version).is_ok() {
            versions.insert(version.to_owned());
        }
    }
    Ok(versions)
}

/// Load retained identities and eligibility from each version's own recorded names.
pub fn retention_records(
    root: &Path,
    keep: &[String],
) -> Result<(NeededImages, wrq_core::Eligibility)> {
    if keep.is_empty() {
        return Err(Error::Invalid(
            "image_prune skipped=no-record version=<none>".into(),
        ));
    }
    let mut needed = NeededImages::default();
    for version in keep {
        let one = expected_for_version(root, version)
            .and_then(|expected| {
                needed_for_versions(root, std::slice::from_ref(version), &expected)
            })
            .map_err(|error| {
                Error::Invalid(format!(
                    "image_prune skipped=no-record version={version}: {error}"
                ))
            })?;
        needed.by_version.extend(one.by_version);
    }
    needed.current = keep.first().cloned().unwrap_or_default();
    needed.previous = keep.get(1).cloned();
    let mut eligibility = wrq_core::Eligibility {
        keep: keep.iter().cloned().collect(),
        ..Default::default()
    };
    for version in recorded_versions(root)? {
        let expected = expected_for_version(root, &version)?;
        let one = needed_for_versions(root, std::slice::from_ref(&version), &expected)?;
        eligibility.recorded_versions.extend(one.by_version);
    }
    Ok((needed, eligibility))
}

fn has_model_check_images(expected: &[String]) -> bool {
    expected
        .iter()
        .any(|name| name.starts_with("ghcr.io/martynovs/wrq-model-check:"))
        || (expected.iter().any(|name| name.starts_with("wrq-tla:"))
            && expected.iter().any(|name| name.starts_with("wrq-quint:")))
}

fn validate_record(record: &Record, expected: &[String]) -> Result<()> {
    if !expected.iter().any(|name| name == "wrq-job:current")
        || !has_model_check_images(expected)
        || !record.needed.contains_key("wrq-launcher")
        || expected
            .iter()
            .any(|name| !record.needed.contains_key(name))
        || record
            .needed
            .values()
            .any(|id| id.as_deref().is_none_or(|id| !canonical_image_id(id)))
    {
        return Err(Error::Invalid(format!(
            "image record for {} has missing names or invalid identities",
            record.version
        )));
    }
    Ok(())
}

/// Load records only when they contain all expected names and valid image identities.
/// The caller must supply the image names required by each requested version; when those differ,
/// it must call separately with each version's authoritative list.
pub fn needed_for_versions(
    root: &Path,
    versions: &[String],
    expected: &[String],
) -> Result<NeededImages> {
    if versions.is_empty()
        || !expected.iter().any(|name| name == "wrq-job:current")
        || !has_model_check_images(expected)
    {
        return Err(Error::Invalid(
            "image versions or required expected names are missing".into(),
        ));
    }
    let mut needed = NeededImages::default();
    for version in versions {
        let record: Record = serde_json::from_slice(&fs::read(path(root, version)?)?)?;
        if record.version != *version || record.format != 2 || record.expected != expected {
            return Err(Error::Invalid(
                "image record version, format or expected names mismatch".into(),
            ));
        }
        validate_record(&record, expected)?;
        needed.by_version.insert(
            version.clone(),
            record.needed.into_values().flatten().collect(),
        );
    }
    needed.current = versions.first().cloned().unwrap_or_default();
    needed.previous = versions.get(1).cloned();
    Ok(needed)
}
