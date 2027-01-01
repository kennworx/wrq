//! Durable image identities captured at the start of a version.
use crate::{
    docker::{Docker, Local},
    image_prune::NeededImages,
    runner::{Error, Result},
};
use rusqlite::params;
use std::{
    collections::BTreeSet,
    fs,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::mpsc::Sender,
    time::{SystemTime, UNIX_EPOCH},
};

struct Record {
    expected: Vec<String>,
    ids: BTreeSet<String>,
}

fn path(root: &Path, version: &str) -> Result<PathBuf> {
    if !wrq_core::is_runner_version(version) {
        return Err(Error::Invalid("invalid image record version".into()));
    }
    Ok(root.join("versions").join(format!("{version}.sqlite")))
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
    if target.try_exists()? {
        return expected_for_version(root, version).map(|_| ());
    }
    let images = docker.list_images()?;
    let resolved = names
        .iter()
        .map(|name| {
            let image = images.iter().find(|image| {
                image
                    .repo_tags
                    .iter()
                    .any(|tag| tag == name || tag.strip_prefix("localhost/") == Some(name.as_str()))
            })?;
            Some((name.as_str(), image.id.as_str()))
        })
        .collect::<Option<Vec<_>>>();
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
    let (Some(launcher), Some(resolved)) = (launcher, resolved) else {
        return Err(incomplete(version));
    };
    save_record(root, version, &launcher, &resolved)
}

fn incomplete(version: &str) -> Error {
    Error::Invalid(format!(
        "image record for {version} has missing names or invalid identities"
    ))
}

fn save_record(root: &Path, version: &str, launcher: &str, images: &[(&str, &str)]) -> Result<()> {
    let target = path(root, version)?;
    if !complete_names(images.iter().map(|(name, _)| *name))
        || !canonical_image_id(launcher)
        || images.iter().any(|(_, id)| !canonical_image_id(id))
    {
        return Err(incomplete(version));
    }
    fs::create_dir_all(root.join("versions"))?;
    let recorded_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(i64::MAX);
    let result = crate::snapshot_db::publish_noclobber(&target, |db| {
        db.execute_batch(
            "CREATE TABLE version_record (
                singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                version TEXT NOT NULL, recorded_ms INTEGER NOT NULL,
                launcher_id TEXT NOT NULL, image_count INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE version_image (
                position INTEGER PRIMARY KEY, name TEXT NOT NULL, image_id TEXT NOT NULL
            ) STRICT;",
        )?;
        db.execute(
            "INSERT INTO version_record VALUES (1,?,?,?,?)",
            params![version, recorded_ms, launcher, images.len()],
        )?;
        let mut insert = db.prepare("INSERT INTO version_image VALUES (?,?,?)")?;
        for (position, (name, id)) in images.iter().enumerate() {
            insert.execute(params![position, name, id])?;
        }
        Ok(())
    });
    match result {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            // Validate the concurrent winner; its original inventory remains authoritative.
            load_record(root, version).map(|_| ())
        }
        other => Ok(other?),
    }
}

#[cfg(feature = "test-http")]
impl crate::MockEngine {
    /// Publish an inspected inventory for retention tests without running Docker.
    pub fn record_version_images(
        root: &Path,
        version: &str,
        launcher: &str,
        images: &[(&str, &str)],
    ) -> Result<()> {
        save_record(root, version, launcher, images)
    }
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

fn load_record(root: &Path, version: &str) -> Result<Record> {
    let record = crate::snapshot_db::load(&path(root, version)?, |db| {
        let (launcher, count) = db.query_row(
            "SELECT launcher_id, image_count FROM version_record WHERE singleton=1 AND version=?",
            [version],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, usize>(1)?)),
        )?;
        let mut ids = BTreeSet::from([launcher]);
        let mut expected = Vec::new();
        let mut query =
            db.prepare("SELECT position, name, image_id FROM version_image ORDER BY position")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            if row.get::<_, usize>(0)? != expected.len() {
                return Err(rusqlite::Error::InvalidQuery);
            }
            expected.push(row.get(1)?);
            ids.insert(row.get(2)?);
        }
        if expected.len() != count {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(Record { expected, ids })
    })?;
    if !complete_names(record.expected.iter().map(String::as_str))
        || record.ids.iter().any(|id| !canonical_image_id(id))
    {
        return Err(incomplete(version));
    }
    Ok(record)
}

/// Return the authoritative names of a usable version record.
pub fn expected_for_version(root: &Path, version: &str) -> Result<Vec<String>> {
    Ok(load_record(root, version)?.expected)
}

/// List versions whose records contain usable authoritative identities.
pub fn recorded_versions(root: &Path) -> Result<BTreeSet<String>> {
    let mut versions = BTreeSet::new();
    visit_records(root, |version, _| {
        versions.insert(version.into());
    })?;
    Ok(versions)
}

fn visit_records(root: &Path, mut visit: impl FnMut(&str, Record)) -> Result<()> {
    let entries = match fs::read_dir(root.join("versions")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        let file = entry.file_name();
        let Some(version) = file.to_str().and_then(|name| name.strip_suffix(".sqlite")) else {
            continue;
        };
        if let Ok(record) = load_record(root, version) {
            visit(version, record);
        }
    }
    Ok(())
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
        let one = load_record(root, version).map_err(|error| {
            Error::Invalid(format!(
                "image_prune skipped=no-record version={version}: {error}"
            ))
        })?;
        needed.by_version.insert(version.clone(), one.ids);
    }
    needed.current = keep.first().cloned().unwrap_or_default();
    needed.previous = keep.get(1).cloned();
    let mut eligibility = wrq_core::Eligibility {
        keep: keep.iter().cloned().collect(),
        ..Default::default()
    };
    visit_records(root, |version, record| {
        eligibility
            .recorded_versions
            .insert(version.into(), record.ids);
    })?;
    Ok((needed, eligibility))
}

fn complete_names<'a>(mut names: impl Iterator<Item = &'a str> + Clone) -> bool {
    names.clone().any(|name| name == "wrq-job:current")
        && (names
            .clone()
            .any(|name| name.starts_with("ghcr.io/martynovs/wrq-model-check:"))
            || (names.clone().any(|name| name.starts_with("wrq-tla:"))
                && names.any(|name| name.starts_with("wrq-quint:"))))
}

/// Load records only when they contain all expected names and valid image identities.
/// The caller must supply the image names required by each requested version; when those differ,
/// it must call separately with each version's authoritative list.
pub fn needed_for_versions(
    root: &Path,
    versions: &[String],
    expected: &[String],
) -> Result<NeededImages> {
    if versions.is_empty() || !complete_names(expected.iter().map(String::as_str)) {
        return Err(Error::Invalid(
            "image versions or required expected names are missing".into(),
        ));
    }
    let mut needed = NeededImages::default();
    for version in versions {
        let record = load_record(root, version)?;
        if record.expected != expected {
            return Err(Error::Invalid(
                "image record expected names mismatch".into(),
            ));
        }
        needed.by_version.insert(version.clone(), record.ids);
    }
    needed.current = versions.first().cloned().unwrap_or_default();
    needed.previous = versions.get(1).cloned();
    Ok(needed)
}
