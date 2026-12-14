//! Read-only inventory of unlabelled wrq-looking and dangling images.
use crate::{
    docker::{Docker, ImageInfo, Local},
    runner::Result,
};
use std::{
    collections::BTreeSet,
    fmt::Write,
    time::{SystemTime, UNIX_EPOCH},
};

fn matching(reference: &str) -> bool {
    let name = reference.strip_prefix("localhost/").unwrap_or(reference);
    let repository = name.rsplit_once(':').map_or(name, |(name, _)| name);
    if repository.contains('/') {
        return false;
    }
    if repository.starts_with("wrq-") {
        return true;
    }
    let Some(rest) = repository.strip_prefix("ruex-ci-") else {
        return false;
    };
    let mut parts = rest.splitn(3, '-');
    let number = |part: Option<&str>| {
        part.is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    };
    number(parts.next())
        && number(parts.next())
        && parts.next().is_some_and(|part| part.starts_with("job"))
}

pub(crate) fn created(image: &ImageInfo) -> Option<u64> {
    image
        .created
        .as_deref()
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .and_then(|date| u64::try_from(date.timestamp_millis()).ok())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Remove,
    Skip(Reason),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    NotMatching,
    Labelled,
    InUse,
    TooYoung,
    NotDangling,
}

pub(crate) fn qualifies(
    image: &ImageInfo,
    now: u64,
    min_age: u64,
    want_dangling: bool,
    used: &BTreeSet<String>,
    docker_dangling: &BTreeSet<String>,
) -> Verdict {
    if image.labels.contains_key("wrq.managed") {
        return Verdict::Skip(Reason::Labelled);
    }
    if image_used(image, used) {
        return Verdict::Skip(Reason::InUse);
    }
    if image.repo_tags.is_empty() {
        if !image.repo_digests.is_empty()
            || !want_dangling
            || !docker_dangling.iter().any(|id| same_id(id, &image.id))
        {
            return Verdict::Skip(Reason::NotDangling);
        }
    } else if !image.repo_tags.iter().all(|tag| matching(tag)) {
        return Verdict::Skip(Reason::NotMatching);
    }
    if created(image)
        .and_then(|time| now.checked_sub(time))
        .is_none_or(|age| age < min_age)
    {
        return Verdict::Skip(Reason::TooYoung);
    }
    Verdict::Remove
}

pub(crate) fn image_used(image: &ImageInfo, used: &BTreeSet<String>) -> bool {
    used.iter().any(|id| {
        same_id(id, &image.id)
            || image
                .repo_tags
                .iter()
                .chain(&image.repo_digests)
                .any(|name| name == id || name.strip_suffix(":latest") == Some(id.as_str()))
    })
}

fn same_id(left: &str, right: &str) -> bool {
    left.trim_start_matches("sha256:") == right.trim_start_matches("sha256:")
}

/// Result of a guarded removal of unlabelled images.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct AdoptReport {
    /// Image ids removed.
    pub removed: Vec<String>,
    /// Image ids retained and why.
    pub skipped: Vec<(String, String)>,
    /// Image ids whose inspection or removal failed.
    pub failed: Vec<(String, String)>,
}

/// Reinspect and remove eligible image ids while excluding admission.
/// `now` is Unix time in milliseconds; `min_age` is a duration in milliseconds.
pub fn adopt_unlabelled(
    ids: &[String],
    now: u64,
    min_age: u64,
    dangling: bool,
    lock: &std::sync::RwLock<()>,
    protected: &[String],
) -> Result<AdoptReport> {
    let names = crate::docker::configured_image_references(protected)?;
    adopt_unlabelled_with(&Local, ids, now, min_age, dangling, lock, &names)
}

pub(crate) fn adopt_unlabelled_with(
    docker: &impl Docker,
    ids: &[String],
    now: u64,
    min_age: u64,
    dangling: bool,
    lock: &std::sync::RwLock<()>,
    protected: &[String],
) -> Result<AdoptReport> {
    let _guard = lock
        .write()
        .map_err(|error| crate::Error::Invalid(format!("admission lock poisoned: {error}")))?;
    let mut report = AdoptReport::default();
    for id in ids {
        let inspect = docker
            .inspect("image", id)
            .and_then(|value| crate::docker::parse_image_inspection(&value.to_string()))
            .and_then(|images| {
                images.into_iter().next().ok_or_else(|| {
                    crate::Error::Invalid("image inspection returned no image".into())
                })
            });
        let image = match inspect {
            Ok(image) => image,
            Err(error) => {
                report.failed.push((id.clone(), error.to_string()));
                continue;
            }
        };
        if image.configured(protected) {
            report.skipped.push((id.clone(), "configured image".into()));
            continue;
        }
        let (used, docker_dangling) = match docker
            .images_in_use()
            .and_then(|used| docker.dangling_images().map(|dangling| (used, dangling)))
        {
            Ok(listings) => listings,
            Err(error) => {
                report.failed.push((id.clone(), error.to_string()));
                continue;
            }
        };
        match qualifies(&image, now, min_age, dangling, &used, &docker_dangling) {
            Verdict::Skip(reason) => report.skipped.push((id.clone(), format!("{reason:?}"))),
            Verdict::Remove => match docker.remove_image_by_id(id) {
                Ok(crate::docker::ImageRemoval::Removed) => {
                    let name = image.repo_tags.first().unwrap_or(&image.id);
                    let age = now.saturating_sub(created(&image).unwrap_or(now)) / 1000;
                    eprintln!("wrq: removed image {name} (unlabelled, {age}s old, not used)");
                    report.removed.push(id.clone());
                }
                Ok(crate::docker::ImageRemoval::NotFound) => {
                    report.skipped.push((id.clone(), "not found".into()));
                }
                Err(error) => report.failed.push((id.clone(), error.to_string())),
            },
        }
    }
    Ok(report)
}

/// One image approved in a preview.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewImage {
    /// Immutable image identity.
    pub id: String,
    /// Names displayed to the operator, or the identity for a dangling image.
    pub names: Vec<String>,
}

/// The image identities and policy shown to an operator before confirmation.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdoptionPreview {
    /// Host explicitly selected when the preview was created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Policy's minimum age in seconds.
    pub min_age_s: u64,
    /// Whether dangling images were included.
    pub dangling: bool,
    /// Exactly the images eligible at preview time.
    pub images: Vec<PreviewImage>,
}

/// Structured inventory of the local engine's images at one instant.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct ImageInventory {
    images: Vec<ImageInfo>,
    used: BTreeSet<String>,
    dangling: BTreeSet<String>,
    now: u64,
}

/// One inspected image in a runner inventory.
#[derive(Debug)]
pub struct InventoryImage {
    /// Immutable image id.
    pub id: String,
    /// Tags and digests referring to the image.
    pub names: Vec<String>,
    /// Age in milliseconds, or none when creation time is unknown or in the future.
    pub age_ms: Option<u64>,
    /// Inspected image labels.
    pub labels: std::collections::BTreeMap<String, String>,
    /// Whether Docker reports the image as dangling.
    pub dangling: bool,
    /// Whether a container uses the image.
    pub used: bool,
}

impl ImageInventory {
    /// Return the inspected images and their derived status at inventory time.
    pub fn images(&self) -> Vec<InventoryImage> {
        self.images
            .iter()
            .map(|image| InventoryImage {
                id: image.id.clone(),
                names: image
                    .repo_tags
                    .iter()
                    .chain(&image.repo_digests)
                    .cloned()
                    .collect(),
                age_ms: created(image).and_then(|time| self.now.checked_sub(time)),
                labels: image.labels.clone(),
                dangling: self.dangling.iter().any(|id| same_id(id, &image.id)),
                used: image_used(image, &self.used),
            })
            .collect()
    }

    /// Capture only identities eligible under the displayed policy.
    pub fn preview(&self, min_age_s: u64, dangling: bool) -> AdoptionPreview {
        let images = self
            .images
            .iter()
            .filter(|image| {
                qualifies(
                    image,
                    self.now,
                    min_age_s.saturating_mul(1000),
                    dangling,
                    &self.used,
                    &self.dangling,
                ) == Verdict::Remove
            })
            .map(|image| PreviewImage {
                id: image.id.clone(),
                names: if image.repo_tags.is_empty() {
                    vec![image.id.clone()]
                } else {
                    image.repo_tags.clone()
                },
            })
            .collect();
        AdoptionPreview {
            host: None,
            min_age_s,
            dangling,
            images,
        }
    }

    /// Render the inventory and mark images eligible under the requested policy.
    pub fn render(&self, min_age_s: u64, want_dangling: bool) -> String {
        render_inventory(self, min_age_s.saturating_mul(1000), want_dangling)
    }
}

/// Read the local engine's structured image inventory.
pub fn image_inventory() -> Result<ImageInventory> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX);
    inventory_structured_with(&Local, now)
}

fn inventory_structured_with(docker: &impl Docker, now: u64) -> Result<ImageInventory> {
    Ok(ImageInventory {
        images: docker.list_images()?,
        used: docker.images_in_use()?,
        dangling: docker.dangling_images()?,
        now,
    })
}

#[cfg(test)]
pub(crate) fn inventory_with(docker: &impl Docker, now: u64) -> Result<String> {
    Ok(inventory_structured_with(docker, now)?.render(86_400, true))
}

fn render_inventory(inventory: &ImageInventory, min_age: u64, want_dangling: bool) -> String {
    let mut output = String::new();
    let ImageInventory {
        images,
        used,
        dangling,
        now,
    } = inventory;
    for image in images {
        let eligible =
            qualifies(image, *now, min_age, want_dangling, used, dangling) == Verdict::Remove;
        let eligibility = if eligible {
            " eligible: would remove with --adopt-unlabelled --yes"
        } else {
            ""
        };
        let age = created(image).map_or_else(
            || "unknown".to_owned(),
            |created| format!("{}s", now.saturating_sub(created) / 1000),
        );
        if image.repo_tags.is_empty()
            && image.repo_digests.is_empty()
            && dangling.iter().any(|id| same_id(id, &image.id))
        {
            let _written = writeln!(
                output,
                "dangling {} age={} size={}B{}",
                image.id, age, image.size, eligibility
            );
        } else if !image.labels.contains_key("wrq.managed") {
            for tag in image.repo_tags.iter().filter(|tag| matching(tag)) {
                let _written = writeln!(output, "unlabelled {tag} age={age}{eligibility}");
            }
        }
    }
    output.push_str("removal needs --adopt-unlabelled --yes\n");
    output
}
