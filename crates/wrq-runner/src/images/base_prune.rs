use crate::docker::{Docker, ImageInfo, Local};
use crate::{runner::Result, ImagePrunePreview};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Preview retention of declared base images on this Docker host without deleting anything.
pub fn preview_base_images(keep: usize, protected: &[String]) -> Result<ImagePrunePreview> {
    Ok(plan(keep, protected)?.0)
}

/// Select the version tags currently eligible for a fenced prune.
pub fn base_image_versions(keep: usize, protected: &[String]) -> Result<Vec<String>> {
    Ok(plan(keep, protected)?.1.into_keys().collect())
}

fn plan(
    keep: usize,
    protected: &[String],
) -> Result<(ImagePrunePreview, BTreeMap<String, ImageInfo>)> {
    let protected = crate::docker::configured_image_references(protected)?;
    let images = Local.list_images()?;
    let used = Local.images_in_use()?;
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for image in &images {
        if let Some((name, tag, created)) = version(image) {
            groups.entry(name).or_default().push((created, tag, image));
        }
    }
    let mut report = ImagePrunePreview::default();
    let mut candidates = BTreeMap::new();
    for versions in groups.values_mut() {
        versions.sort_unstable_by_key(|(created, tag, _)| std::cmp::Reverse((*created, *tag)));
        for (index, (_, tag, image)) in versions.iter().enumerate() {
            let action = if index < keep
                || image.repo_tags.len() != 1
                || image.configured(&protected)
                || crate::image_inventory::image_used(image, &used)
            {
                report.keep += 1;
                "kept"
            } else {
                candidates.insert((*tag).to_owned(), (*image).clone());
                report.would_remove += 1;
                report.bytes = report.bytes.saturating_add(image.size);
                "would remove"
            };
            let _written = writeln!(report.text, "{action} {tag}");
        }
    }
    Ok((report, candidates))
}

/// Recheck retention, labels, aliases and container use before removing a fenced batch.
pub fn remove_base_image_versions(
    keep: usize,
    protected: &[String],
    versions: &[String],
) -> Result<ImagePrunePreview> {
    use crate::docker::{parse_image_inspection, text, words};
    let (_, candidates) = plan(keep, protected)?;
    let mut report = ImagePrunePreview::default();
    for tag in versions {
        if let Some(image) = candidates.get(tag) {
            let inspected = text(&words(&["image", "inspect", &image.id]))?;
            let same = parse_image_inspection(&inspected)?.iter().any(|now| {
                now.id == image.id
                    && now.labels == image.labels
                    && now.repo_tags == image.repo_tags
                    && !now.configured(protected)
            });
            if same && !crate::image_inventory::image_used(image, &Local.images_in_use()?) {
                text(&words(&["image", "rm", "--no-prune", &image.id]))?;
                report.bytes = report.bytes.saturating_add(image.size);
                let _written = writeln!(report.text, "removed {tag}");
                continue;
            }
        }
        report.keep += 1;
        let _written = writeln!(report.text, "skipped {tag}: changed, protected or in use");
    }
    Ok(report)
}

/// Refuse intake clearance when a running job could still name the versions.
pub fn check_intake_quiescence() -> Result<()> {
    use crate::docker::{inspect, parse_image_inspection, text, words};
    let ids = text(&words(&["ps", "-q", "--no-trunc"]))?;
    let containers = inspect(&ids.lines().map(str::to_owned).collect::<Vec<_>>())?;
    for container in &containers {
        let labels = &container.config.labels;
        if let Some(job) = labels
            .get("wrq.job")
            .or_else(|| labels.get(crate::container_api_proxy::TASK_OWNER_LABEL))
        {
            return Err(crate::Error::Docker(format!(
                "running job {job} may still name base image versions"
            )));
        }
    }
    // One image inspection, with no per-image retries. A failed read refuses clearance.
    if !containers.is_empty() {
        let mut args = words(&["image", "inspect"]);
        args.extend(
            containers
                .iter()
                .map(|container| container.image.clone())
                .collect::<std::collections::BTreeSet<_>>(),
        );
        let images = parse_image_inspection(&text(&args)?)?;
        if let Some(image) = images.iter().find(|image| version(image).is_some()) {
            let id = image.id.trim_start_matches("sha256:");
            let name = containers
                .iter()
                .find(|c| {
                    c.image.trim_start_matches("sha256:") == id
                        || image.repo_tags.contains(&c.image)
                })
                .map_or(id, |c| c.name.as_str());
            return Err(crate::Error::Docker(format!(
                "running container using a base image version: {name}"
            )));
        }
    }
    Ok(())
}

fn version(image: &ImageInfo) -> Option<(&str, &str, u64)> {
    if image.labels.get("wrq.managed")? != "true"
        || image.labels.get("wrq.component")? != "job-base-image"
    {
        return None;
    }
    let pin = image.labels.get("wrq.pin")?;
    let created = image.labels.get("wrq.created")?.parse().ok()?;
    image.repo_tags.iter().find_map(|tag| {
        let (name, tag_pin) = tag.rsplit_once(':')?;
        (tag_pin == pin && tag_pin != "current" && name.starts_with("localhost/")).then_some((
            name,
            tag.as_str(),
            created,
        ))
    })
}
