//! Pure image retention decisions. Docker inspection and removal belong to the runner.
use crate::version_order as order;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// An inspected image and its tags. Only the four wrq-built image components are in scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageInfo {
    /// Docker image id, shared by all tags of this image.
    pub id: String,
    /// Whether the inspected image has `wrq.managed=true`.
    pub managed: bool,
    /// Value of `wrq.component`.
    pub component: String,
    /// Value of `wrq.version`, if present.
    pub version: Option<String>,
    /// Original content tag from `wrq.image.content`, if present.
    pub content: Option<String>,
    /// All image references currently attached to the id; empty means dangling.
    pub tags: Vec<String>,
}

/// Why an image reference is kept or removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImagePruneReason {
    /// An image outside wrq's ownership.
    Unmanaged,
    /// A job or other managed image outside the four long-lived image components.
    OutOfScope,
    /// An older image without version metadata; orphan discovery is a later step.
    Unversioned,
    /// The labelled version has no usable record.
    NoRecord,
    /// The image identity is absent from its labelled version's record.
    UnrecordedIdentity,
    /// At least one container uses this image id.
    InUse,
    /// A reference is explicitly protected by host configuration or a pin.
    Protected,
    /// A retained version needs this image or its label names a retained version.
    Needed,
    /// A version tag is obsolete, but another tag keeps the image id needed.
    StaleTag,
    /// No retained version needs this image.
    NotNeeded,
}

/// A decision for each image reference (or the id of a dangling image).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImagePrunePlan {
    /// References to remove; removing a tag of a needed id only untags it.
    pub remove: Vec<(String, ImagePruneReason)>,
    /// References that must remain.
    pub keep: Vec<(String, ImagePruneReason)>,
}

/// Versions with usable records and versions retained by the caller.
#[derive(Clone, Debug, Default)]
pub struct Eligibility {
    /// Image identities in each usable version record.
    pub recorded_versions: BTreeMap<String, BTreeSet<String>>,
    /// Versions retained by policy.
    pub keep: BTreeSet<String>,
}

/// Plan removals using image ids needed by each version, without making Docker calls.
///
/// The running version is always retained, even for a zero limit. The explicit previous version
/// is preferred for rollback when the limit permits it; older known versions fill the remaining
/// slots in numeric version order. `protected_names` protects the whole id, not just one alias.
/// Labels and retained identities conservatively protect every reference of an image.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "inventory, identities and policy are explicit inputs"
)]
pub fn plan_image_prune<S: std::hash::BuildHasher>(
    images: &[ImageInfo],
    needed_by_version: &BTreeMap<String, BTreeSet<String>>,
    current: &str,
    previous: Option<&str>,
    keep_versions: usize,
    in_use: &HashSet<String, S>,
    protected_names: &[String],
    eligibility: &Eligibility,
) -> ImagePrunePlan {
    let mut versions = BTreeSet::from([current.to_owned()]);
    let limit = keep_versions.max(1);
    if limit > 1 {
        if let Some(previous) = previous {
            versions.insert(previous.to_owned());
        }
    }
    let mut older: Vec<&String> = needed_by_version
        .keys()
        .filter(|v| order(v) < order(current))
        .collect();
    older.sort_by_key(|v| std::cmp::Reverse(order(v)));
    for version in older {
        if versions.len() >= limit {
            break;
        }
        versions.insert(version.clone());
    }
    let needed: HashSet<&str> = versions
        .iter()
        .filter_map(|v| needed_by_version.get(v))
        .flat_map(|ids| ids.iter().map(String::as_str))
        .collect();
    let mut plan = ImagePrunePlan::default();
    for image in images {
        let refs: Vec<&str> = if image.tags.is_empty() {
            vec![&image.id]
        } else {
            image.tags.iter().map(String::as_str).collect()
        };
        let reason = if !image.managed {
            Some(ImagePruneReason::Unmanaged)
        } else if !matches!(
            image.component.as_str(),
            "runner-image" | "ci-image" | "model-check-image" | "tla-image" | "quint-image"
        ) {
            Some(ImagePruneReason::OutOfScope)
        } else if image.version.is_none() {
            Some(ImagePruneReason::Unversioned)
        } else if image
            .version
            .as_ref()
            .is_some_and(|v| !eligibility.recorded_versions.contains_key(v))
        {
            Some(ImagePruneReason::NoRecord)
        } else if image.version.as_ref().is_some_and(|v| {
            eligibility
                .recorded_versions
                .get(v)
                .is_some_and(|ids| !ids.contains(&image.id))
        }) {
            Some(ImagePruneReason::UnrecordedIdentity)
        } else if image
            .version
            .as_ref()
            .is_some_and(|v| eligibility.keep.contains(v))
            || eligibility.keep.iter().any(|v| {
                needed_by_version
                    .get(v)
                    .is_some_and(|ids| ids.contains(&image.id))
            })
        {
            Some(ImagePruneReason::Needed)
        } else if in_use.contains(&image.id) {
            Some(ImagePruneReason::InUse)
        } else if protected_names.contains(&image.id)
            || refs.iter().any(|r| protected_names.iter().any(|p| p == r))
        {
            Some(ImagePruneReason::Protected)
        } else {
            None
        };
        for reference in refs {
            let decision = if let Some(reason) = reason {
                reason
            } else if needed.contains(image.id.as_str()) {
                ImagePruneReason::Needed
            } else if image.version.as_ref().is_some_and(|v| versions.contains(v)) {
                ImagePruneReason::Needed
            } else {
                ImagePruneReason::NotNeeded
            };
            let target = if matches!(
                decision,
                ImagePruneReason::StaleTag | ImagePruneReason::NotNeeded
            ) {
                &mut plan.remove
            } else {
                &mut plan.keep
            };
            target.push((reference.to_owned(), decision));
        }
    }
    plan
}
