//! Runner-local execution of the pure image retention plan.
#![expect(dead_code, reason = "the prune command is wired in the next step")]

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use wrq_core::{plan_image_prune, ImagePruneReason};

use crate::{
    docker::{Docker, ImageInfo},
    image_claims::Claims,
    runner::Result,
};
use serde::{Deserialize, Serialize};

/// A read-only plan for runner image retention.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ImagePrunePreview {
    /// Per-reference decisions and summary.
    pub text: String,
    /// Number of whole image ids that would be removed.
    pub would_remove: usize,
    /// Number of image ids retained, including those losing only stale tags.
    pub keep: usize,
    /// Sum of Docker's image sizes; shared layers may be counted more than once.
    pub bytes: u64,
}

/// Preview pruning on the local runner's Docker host. `protected` holds image references in use by host configuration.
pub fn preview_images(current: &str, protected: &[String]) -> Result<ImagePrunePreview> {
    let _ = (current, protected);
    Err(crate::Error::Invalid("error: image retention metadata is not recorded yet (the previous version and its needed image ids): the version-switch prune of B2c provides it".into()))
}

pub(crate) fn preview_images_with(
    docker: &impl Docker,
    current: &str,
    protected: &[String],
) -> Result<ImagePrunePreview> {
    let _ = docker;
    preview_images(current, protected)
}

/// Image identities captured for versions in retention order.
#[derive(Debug, Default)]
pub struct NeededImages {
    /// Resolved image ids by version.
    pub by_version: BTreeMap<String, BTreeSet<String>>,
    /// Running version.
    pub current: String,
    /// Previous version, when known.
    pub previous: Option<String>,
}

#[derive(Debug)]
pub(crate) struct PruneReport {
    pub removed: Vec<(String, ImagePruneReason)>,
    pub kept: Vec<(String, ImagePruneReason)>,
    pub failed: Vec<(String, String)>,
    pub dry_run: bool,
}

impl fmt::Display for PruneReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (name, reason) in &self.removed {
            writeln!(
                f,
                "{} {name}: {reason:?}",
                if self.dry_run {
                    "would remove"
                } else {
                    "removed"
                }
            )?;
        }
        for (name, reason) in &self.kept {
            writeln!(f, "kept {name}: {reason:?}")?;
        }
        for (name, reason) in &self.failed {
            writeln!(f, "failed {name}: {reason}")?;
        }
        Ok(())
    }
}

/// Prune against complete retained version records on this Docker host.
pub fn prune_recorded(
    root: &std::path::Path,
    keep: &[String],
    protected: &[String],
    batch: std::num::NonZeroUsize,
) -> Result<()> {
    let (needed, eligibility) = crate::image_records::retention_records(root, keep)?;
    let report = crate::docker::with_inventory_batch(batch, || {
        let protected = crate::docker::configured_image_references(protected)?;
        let docker = crate::docker::Local;
        // Use the same attempt root that the runner's reload guard checks.
        let claims = Claims::new(&root.join("attempts"), "");
        let mut log = String::new();
        let result = execute_prune(
            &docker,
            &needed,
            keep.len(),
            &protected,
            Some(&|id: &str, tag: Option<&str>| remove_recorded(&docker, &claims, id, tag)),
            &mut log,
            &eligibility,
        );
        eprint!("{log}");
        result
    })?;
    eprintln!(
        "image_prune removed={} kept={} refused={}",
        report.removed.len(),
        report.kept.len(),
        report.failed.len()
    );
    Ok(())
}

#[cfg(test)]
pub(crate) fn prune_recorded_with(
    docker: &impl Docker,
    root: &std::path::Path,
    keep: &[String],
    protected: &[String],
) -> Result<PruneReport> {
    let (needed, eligibility) = crate::image_records::retention_records(root, keep)?;
    prune_images(docker, &needed, keep.len(), protected, false, &eligibility)
}

#[cfg(test)]
pub(crate) fn prune_images(
    docker: &impl Docker,
    needed: &NeededImages,
    keep_versions: usize,
    protected_names: &[String],
    dry_run: bool,
    eligibility: &wrq_core::Eligibility,
) -> Result<PruneReport> {
    let mut log = String::new();
    let result = prune_images_with_log(
        docker,
        needed,
        keep_versions,
        protected_names,
        dry_run,
        &mut log,
        eligibility,
    );
    eprint!("{log}");
    result
}

#[cfg(test)]
pub(crate) fn prune_images_with_log(
    docker: &impl Docker,
    needed: &NeededImages,
    keep_versions: usize,
    protected_names: &[String],
    dry_run: bool,
    log: &mut String,
    eligibility: &wrq_core::Eligibility,
) -> Result<PruneReport> {
    let remove = |id: &str, tag: Option<&str>| {
        check_recorded_tag(docker, id, tag)?;
        docker.remove_image_by_id(id).map(|_| ())
    };
    execute_prune(
        docker,
        needed,
        keep_versions,
        protected_names,
        (!dry_run).then_some(&remove),
        log,
        eligibility,
    )
}

fn remove_recorded(
    docker: &impl Docker,
    claims: &Claims,
    id: &str,
    tag: Option<&str>,
) -> Result<()> {
    check_recorded_tag(docker, id, tag)?;
    // Inspect is not atomic with deletion. Use the immutable ID even for a tagged
    // image, so a subsequent retag cannot redirect the write to another image.
    // A settled refusal clears the reservation but remains a failure in the report.
    claims
        .with_sweep_removal(id, || match docker.remove_image_by_id(id) {
            Ok(_) => Ok(Ok(())),
            Err(error) if crate::docker::image_removal_refused(&error) => Ok(Err(error)),
            Err(error) => Err(error),
        })?
        .ok_or_else(|| crate::Error::Invalid(format!("image {id} is claimed or reserved")))?
}

fn check_recorded_tag(docker: &impl Docker, id: &str, tag: Option<&str>) -> Result<()> {
    if let Some(tag) = tag {
        let image = docker.inspect("image", tag)?;
        let tags = image
            .pointer("/0/RepoTags")
            .and_then(serde_json::Value::as_array)
            .map(Vec::as_slice);
        if image.pointer("/0/Id").and_then(serde_json::Value::as_str) != Some(id)
            || !matches!(tags, Some([only]) if only == tag)
        {
            return Err(crate::Error::Invalid(format!(
                "image {id} does not have {tag} as its sole tag; leaving it in place"
            )));
        }
    }
    Ok(())
}

fn execute_prune(
    docker: &impl Docker,
    needed: &NeededImages,
    keep_versions: usize,
    protected_names: &[String],
    remove: Option<&impl Fn(&str, Option<&str>) -> Result<()>>,
    log: &mut String,
    eligibility: &wrq_core::Eligibility,
) -> Result<PruneReport> {
    let images = docker.list_images()?;
    let in_use: HashSet<_> = docker.images_in_use()?.into_iter().collect();
    Ok(plan_images(
        docker,
        &images,
        &in_use,
        needed,
        keep_versions,
        protected_names,
        remove,
        log,
        eligibility,
    ))
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "inventory, retention policy and execution options remain explicit"
)]
fn plan_images(
    docker: &impl Docker,
    images: &[ImageInfo],
    in_use: &HashSet<String>,
    needed: &NeededImages,
    keep_versions: usize,
    protected_names: &[String],
    remove: Option<&impl Fn(&str, Option<&str>) -> Result<()>>,
    log: &mut String,
    eligibility: &wrq_core::Eligibility,
) -> PruneReport {
    let current_version = &needed.current;
    let input: Vec<_> = images
        .iter()
        .map(|image| {
            let labels = &image.labels;
            // Runner images are handled only by the identity-based sweep, never by tag.
            let managed = !crate::image_sweep::runner_image(image)
                && labels.get("wrq.managed").is_some_and(|v| v == "true");
            let version = labels.get("wrq.version").cloned();
            wrq_core::ImageInfo {
                id: image.id.clone(),
                managed,
                component: labels.get("wrq.component").cloned().unwrap_or_default(),
                version,
                content: labels.get("wrq.image.content").cloned(),
                tags: image.repo_tags.clone(),
            }
        })
        .collect();
    let protected_ids: Vec<_> = images
        .iter()
        .filter(|image| image.configured(protected_names))
        .map(|image| image.id.clone())
        .collect();
    let plan = plan_image_prune(
        &input,
        &needed.by_version,
        current_version,
        needed.previous.as_deref(),
        keep_versions,
        in_use,
        &protected_ids,
        eligibility,
    );
    let mut report = PruneReport {
        removed: Vec::new(),
        kept: plan.keep,
        failed: Vec::new(),
        dry_run: remove.is_none(),
    };
    for image in &input {
        let refs: Vec<&str> = if image.tags.is_empty() {
            vec![&image.id]
        } else {
            image.tags.iter().map(String::as_str).collect()
        };
        let decisions: Vec<_> = plan
            .remove
            .iter()
            .filter(|(name, _)| refs.contains(&name.as_str()))
            .collect();
        if decisions.is_empty() {
            continue;
        }
        let Some(remove) = remove else {
            report.removed.extend(decisions.into_iter().cloned());
            continue;
        };
        if image.tags.is_empty() {
            let name = decisions
                .first()
                .map_or(image.id.as_str(), |(name, _)| name.as_str());
            match remove(&image.id, None) {
                Ok(()) => {
                    log.push_str(&format!(
                        "wrq: removed image {name} (not needed by {current_version})\n"
                    ));
                    report.removed.extend(decisions.into_iter().cloned());
                }
                Err(error) => {
                    let reason = error.to_string();
                    log.push_str(&format!("wrq: could not remove image {name}: {reason}\n"));
                    report.failed.push((name.to_owned(), reason));
                }
            }
        } else {
            let whole = decisions
                .iter()
                .all(|(_, reason)| *reason == ImagePruneReason::NotNeeded);
            let mut removed = Vec::new();
            let mut failed = false;
            for (name, reason) in decisions {
                match remove(&image.id, Some(name)) {
                    Ok(()) => removed.push((name.clone(), *reason)),
                    Err(error) => {
                        failed = true;
                        let reason = error.to_string();
                        log.push_str(&format!("wrq: could not remove image {name}: {reason}\n"));
                        report.failed.push((name.clone(), reason));
                    }
                }
            }
            if whole && !failed {
                let remaining = docker.list_images();
                let error = match remaining {
                    Ok(images) if images.iter().any(|item| item.id == image.id) => {
                        Some("still referenced".to_owned())
                    }
                    Ok(_) => None,
                    Err(error) => Some(error.to_string()),
                };
                if let Some(reason) = error {
                    log.push_str(&format!(
                        "wrq: could not remove image {}: {reason}\n",
                        image.id
                    ));
                    report.failed.push((image.id.clone(), reason));
                }
            }
            for (name, reason) in removed {
                log.push_str(&format!(
                    "wrq: removed image {name} (not needed by {current_version})\n"
                ));
                report.removed.push((name, reason));
            }
        }
    }
    report
}
