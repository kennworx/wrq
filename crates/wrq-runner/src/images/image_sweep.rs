//! Automatic cleanup independent of the declared base-image prune fence.
use crate::{
    docker::{self, local_image_name as local, Docker, ImageInfo},
    runner::Result,
    ImagePrunePreview, Runner,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[path = "image_sweep_progress.rs"]
mod progress;

#[cfg(test)]
#[path = "tests/image_sweep_tests.rs"]
mod tests;

fn label<'a>(image: &'a ImageInfo, name: &str) -> &'a str {
    image.labels.get(name).map_or("", String::as_str)
}

/// Live queued build keys; `None` means a probe has not resolved its keys yet (fail closed).
pub type SweepBuildKeys = Mutex<Option<BTreeSet<String>>>;

impl Runner {
    /// Record the coordinator's latest queued build-key snapshot for standalone-runner image sweep.
    pub fn note_remote_sweep_keys(&self, keys: Option<BTreeSet<String>>) {
        self.note_remote_sweep_keys_at(keys, Instant::now());
    }

    pub(crate) fn note_remote_sweep_keys_at(&self, keys: Option<BTreeSet<String>>, now: Instant) {
        let mut stored = self
            .remote_sweep_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *stored = keys;
        *self
            .remote_sweep_keys_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(now);
    }

    /// Return the coordinator-supplied queued build keys, clearing them to `None` if stale.
    #[must_use]
    pub fn remote_sweep_keys(&self, max_age: Duration) -> Arc<SweepBuildKeys> {
        self.remote_sweep_keys_at(Instant::now(), max_age)
    }

    pub(crate) fn remote_sweep_keys_at(
        &self,
        now: Instant,
        max_age: Duration,
    ) -> Arc<SweepBuildKeys> {
        let mut stored = self
            .remote_sweep_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stale = self
            .remote_sweep_keys_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_none_or(|at| now.saturating_duration_since(at) > max_age);
        if stale {
            *stored = None;
        }
        drop(stored);
        Arc::clone(&self.remote_sweep_keys)
    }
}

fn owned_build_key<'a>(image: &'a ImageInfo, prefix: &str) -> Option<&'a str> {
    image.repo_tags.iter().find_map(|tag| {
        local(tag)
            .strip_prefix(prefix)
            .filter(|key| crate::image_build::build_key(key))
    })
}

fn protected_image(image: &ImageInfo, configured: &[String]) -> bool {
    runner_image(image) || pinned_or_configured(image, configured)
}

pub(crate) fn runner_image(image: &ImageInfo) -> bool {
    label(image, "wrq.component") == "runner-image"
        || image
            .repo_tags
            .iter()
            .any(|tag| local(tag).starts_with("wrq-runner:"))
}

fn pinned_or_configured(image: &ImageInfo, configured: &[String]) -> bool {
    matches!(
        label(image, "wrq.component"),
        "job-base-image" | "ci-image" | "model-check-image" | "tla-image" | "quint-image"
    ) || image.configured(configured)
        || image.repo_tags.iter().any(|tag| {
            let tag = local(tag);
            tag.ends_with(":current")
                || [
                    "wrq-job:",
                    "ghcr.io/martynovs/wrq-model-check:",
                    "wrq-tla:",
                    "wrq-quint:",
                ]
                .iter()
                .any(|prefix| tag.starts_with(prefix))
        })
}

/// Age floors for a single image sweep, in seconds.
#[derive(Clone, Copy)]
pub struct ImageSweepAges {
    /// Age floor for ordinary tagged job images.
    pub job_secs: u64,
    /// Age floor for runner-scoped prepared images.
    pub prepared_secs: u64,
}

impl From<&wrq_core::HostConfig> for ImageSweepAges {
    fn from(config: &wrq_core::HostConfig) -> Self {
        Self {
            job_secs: config.image_job_min_age_secs,
            prepared_secs: config.image_prepared_min_age_secs,
        }
    }
}

fn eligible(
    image: &ImageInfo,
    runner: &Runner,
    now: u64,
    dangling: bool,
    ages: ImageSweepAges,
    min_age: Option<u64>,
) -> bool {
    let age = if image
        .repo_tags
        .iter()
        .any(|tag| local(tag).starts_with("wrq-build/"))
    {
        if label(image, "wrq.image.runner") != runner.instance() {
            return false;
        }
        ages.prepared_secs
    } else {
        min_age.unwrap_or(ages.job_secs)
    };
    (dangling && min_age.is_none())
        || ((dangling || label(image, "wrq.component") == "job")
            && creation_ms(image)
                .is_some_and(|created| now.saturating_sub(created) > age.saturating_mul(1000)))
}

fn creation_ms(image: &ImageInfo) -> Option<u64> {
    label(image, "wrq.created").parse().ok()
}

/// Runner version retention for one named runner on the engine.
pub struct VersionImages {
    owner: String,
    running: String,
    protected: Vec<String>,
}

impl VersionImages {
    /// Protect the supplied launcher, rollback and volume versions in addition to the running version.
    #[must_use]
    pub fn new(owner: &str, running: &str, protected: Vec<String>) -> Self {
        Self {
            owner: owner.into(),
            running: running.into(),
            protected,
        }
    }

    fn version<'a>(&self, image: &'a ImageInfo, host: &str) -> Option<&'a str> {
        let version = label(image, "wrq.version");
        (label(image, "wrq.managed") == "true"
            && label(image, "wrq.component") == "runner-image"
            && label(image, "wrq.host") == host
            && label(image, "wrq.runner") == self.owner
            && wrq_core::is_runner_version(version)
            && image
                .repo_tags
                .iter()
                .any(|tag| local(tag).strip_prefix("wrq-runner:") == Some(version)))
        .then_some(version)
    }

    fn selected(&self, image: &ImageInfo) -> bool {
        image
            .repo_tags
            .iter()
            .filter_map(|tag| local(tag).strip_prefix("wrq-runner:"))
            .any(|version| {
                version == self.running || self.protected.iter().any(|keep| keep == version)
            })
    }

    fn obsolete(&self, images: &[ImageInfo], host: &str) -> BTreeSet<String> {
        let running = wrq_core::version_order(&self.running);
        let older: BTreeSet<_> = images
            .iter()
            .filter_map(|image| self.version(image, host))
            .map(wrq_core::version_order)
            .filter(|order| *order < running)
            .collect();
        let Some(cutoff) = older.iter().rev().nth(1) else {
            return BTreeSet::new();
        };
        images
            .iter()
            .filter_map(|image| {
                let version = self.version(image, host)?;
                (wrq_core::version_order(version) < *cutoff
                    && !self.protected.iter().any(|keep| keep == version))
                .then(|| image.id.clone())
            })
            .collect()
    }
}

fn report_dual_tags(images: &[ImageInfo], obsolete: &BTreeSet<String>) {
    let (count, bytes) = images
        .iter()
        .filter(|image| image.repo_tags.len() > 1 && obsolete.contains(&image.id))
        .fold((0, 0_u64), |(count, bytes), image| {
            (count + 1, bytes.saturating_add(image.size))
        });
    eprintln!("wrq: kept {count} obsolete multi-tag runner images ({bytes} bytes, shared layers may be counted more than once); no identity-conditional untag; see the one-time operator procedure");
}

pub(crate) fn remove_by_id(id: &str) -> Result<()> {
    remove_ids(std::iter::once(id))
}

fn prune_stale_dangling() -> Result<()> {
    let args = docker::words(&["image", "prune", "--force", "--filter", "until=3h"]);
    docker::with_read_deadline(Duration::from_secs(docker::READ_BOUND), || {
        docker::command_within(docker::READ_BOUND, &args).map(|_| ())
    })
}

fn remove_ids<'a>(ids: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let mut args = docker::words(&["image", "rm"]);
    args.extend(ids.into_iter().map(str::to_owned));
    // Do not cancel writes on stop. A timeout bounds the CLI, not the daemon;
    // the durable claim reservation remains if the command does not succeed.
    docker::with_read_deadline(Duration::from_secs(docker::READ_BOUND), || {
        docker::command_within(docker::READ_BOUND, &args).map(|_| ())
    })
}

fn keep_reason(
    image: &ImageInfo,
    used: &BTreeSet<String>,
    protection: impl FnOnce() -> Option<&'static str>,
    eligible: impl FnOnce() -> bool,
) -> Option<&'static str> {
    if !managed(image) {
        Some("not managed by wrq")
    } else if used.contains(&image.id) {
        Some("used by a container")
    } else if let Some(reason) = protection() {
        Some(reason)
    } else if image.repo_tags.len() > 1 {
        Some("multiple tags")
    } else if !eligible() {
        Some("not sweep eligible (component, owner or age)")
    } else {
        None
    }
}

type SweepInventory = (Vec<ImageInfo>, BTreeSet<String>, BTreeSet<String>);

fn sweep_inventory(stop: &Arc<AtomicBool>) -> Result<SweepInventory> {
    let docker = docker::Local;
    docker::sweep_reads(stop, || {
        Ok((
            docker.list_images()?,
            docker.dangling_images()?,
            docker.images_in_use()?,
        ))
    })
}

impl Runner {
    fn resolve_sweep_protection(
        &self,
        names: &[String],
        stop: &Arc<AtomicBool>,
    ) -> Result<Vec<String>> {
        docker::with_inventory_batch(self.config().image_inspect_batch, || {
            docker::sweep_reads(stop, || docker::configured_image_references(names))
        })
    }

    fn configured_sweep_ages(&self) -> ImageSweepAges {
        ImageSweepAges {
            job_secs: self.config().image_job_min_age_secs,
            prepared_secs: self.config().image_prepared_min_age_secs,
        }
    }

    /// The most recent image report, served without contacting the engine.
    #[must_use]
    pub fn image_report(&self) -> Option<wrq_core::ImageReport> {
        self.image_report.lock().ok()?.clone()
    }

    /// Preview eligible job images, excluding those protected by claims or reservations.
    pub fn preview_job_images(
        &self,
        now: u64,
        min_age: Option<u64>,
        stop: &Arc<AtomicBool>,
        ages: ImageSweepAges,
    ) -> Result<ImagePrunePreview> {
        let names = self.configured_images()?;
        let configured = self.resolve_sweep_protection(&names, stop)?;
        let (candidates, kept) =
            self.job_image_candidates(now, min_age, stop, ages, &configured)?;
        Ok(preview(&candidates, &kept))
    }

    fn job_image_candidates(
        &self,
        now: u64,
        min_age: Option<u64>,
        stop: &Arc<AtomicBool>,
        ages: ImageSweepAges,
        configured: &[String],
    ) -> Result<(Vec<ImageInfo>, BTreeMap<&'static str, usize>)> {
        let (images, dangling, used) =
            docker::with_inventory_batch(self.config().image_inspect_batch, || {
                sweep_inventory(stop)
            })?;
        let mut kept = BTreeMap::new();
        let mut candidates: Vec<_> = images
            .into_iter()
            .filter(|image| {
                let is_eligible = || {
                    eligible(
                        image,
                        self,
                        now,
                        dangling.contains(&image.id) && image.repo_tags.is_empty(),
                        ages,
                        min_age,
                    )
                };
                let protection = || {
                    protected_image(image, configured).then(|| {
                        if runner_image(image) {
                            "runner image protected by version policy"
                        } else {
                            "base, alias, pinned or configured image"
                        }
                    })
                };
                if let Some(reason) = keep_reason(image, &used, protection, is_eligible) {
                    *kept.entry(reason).or_default() += 1;
                    false
                } else {
                    true
                }
            })
            .collect();
        let ids: Vec<_> = candidates.iter().map(|image| image.id.clone()).collect();
        let available: BTreeSet<_> = self
            .image_claims()
            .sweep_candidates(&ids)?
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        if available.len() < ids.len() {
            kept.insert("claimed or reserved", ids.len() - available.len());
            candidates.retain(|image| available.contains(&image.id));
        }
        candidates.sort_by_key(newest_first);
        Ok((candidates, kept))
    }

    /// Preview and apply a confirmed cleanup while the caller keeps the engine quiescent.
    /// Report acknowledged batches even if a later batch fails.
    pub fn clean_job_images(
        &self,
        now: u64,
        min_age: Option<u64>,
        stop: &Arc<AtomicBool>,
        report: &mut ImagePrunePreview,
        ages: ImageSweepAges,
        mut progress: impl FnMut(&str),
    ) -> Result<()> {
        let pass = self.sweep_pass_lock()?;
        pass.try_lock().map_err(|error| {
            crate::Error::Invalid(format!("cannot fence scheduled image sweep: {error}"))
        })?;
        let alias = crate::image_build::alias_lock(&self.builds.alias_lock_path())?;
        alias.try_lock().map_err(|error| {
            crate::Error::Invalid(format!(
                "cannot fence alias publication and scheduled sweep: {error}"
            ))
        })?;
        let claims = self.image_claims();
        let gate = claims.open_lock()?;
        gate.try_lock().map_err(|error| {
            crate::Error::Invalid(format!("cannot fence prepared image claims: {error}"))
        })?;
        let names = self.configured_images()?;
        let configured = self.resolve_sweep_protection(&names, stop)?;
        let (candidates, kept) =
            self.job_image_candidates(now, min_age, stop, ages, &configured)?;
        progress(&preview(&candidates, &kept).text);
        let mut changed = 0;
        let batches = candidates.chunks(32);
        let total = batches.len();
        report.text = "Removed 0 images; skipped 0 with changed tags.\n".into();
        for (index, batch) in batches.enumerate() {
            let result = self.clean_job_image_batch(batch, stop, report, &mut changed, &configured);
            report.text = format!("Removed {} images (estimated {} bytes, including shared layers); skipped {changed} with changed tags.\n", report.would_remove, report.bytes);
            result?;
            progress(&format!(
                "Finished batch {}/{total}: {} images removed so far.\n",
                index + 1,
                report.would_remove
            ));
        }
        Ok(())
    }

    fn clean_job_image_batch(
        &self,
        batch: &[ImageInfo],
        stop: &Arc<AtomicBool>,
        report: &mut ImagePrunePreview,
        changed: &mut usize,
        configured: &[String],
    ) -> Result<()> {
        check_cleanup_stop(stop)?;
        let ids: Vec<_> = batch.iter().map(|image| image.id.clone()).collect();
        let current = docker::with_inventory_batch(self.config().image_inspect_batch, || {
            docker::sweep_reads(stop, || docker::inspect_images(&ids))
        })?;
        let approved: Vec<_> = batch
            .iter()
            .filter(|before| {
                let Some(after) = current.iter().find(|after| before.id == after.id) else {
                    return false;
                };
                if before.repo_tags != after.repo_tags {
                    *changed += 1;
                    return false;
                }
                !protected_image(after, configured)
            })
            .collect();
        let claims = self.image_claims();
        let ids: Vec<_> = approved.iter().map(|image| image.id.clone()).collect();
        let reserved = claims.sweep_candidates(&ids)?;
        if !reserved.is_empty() {
            claims.reserve_sweep_batch(reserved.iter().map(|(_, marker)| marker.as_path()))?;
            let ready = check_cleanup_stop(stop);
            if ready.is_ok() {
                remove_ids(reserved.iter().map(|(id, _)| id.as_str()))?;
                report.would_remove += reserved.len();
                report.bytes = report.bytes.saturating_add(image_bytes(
                    approved
                        .into_iter()
                        .filter(|image| reserved.iter().any(|(id, _)| id == &image.id)),
                ));
            }
            for (_, marker) in reserved {
                std::fs::remove_file(marker)?;
            }
            ready?;
        }
        Ok(())
    }

    pub(crate) fn queue_teardown_images(&self, ids: impl Iterator<Item = String>) {
        let queued = Instant::now();
        let mut pending = self
            .teardown_images
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.extend(ids.map(|id| (id, queued)));
    }

    fn teardown_grace(&self) -> Duration {
        Duration::from_secs(self.config().image_teardown_grace_secs)
    }

    /// Whether the runner has prepared image cleanup ready to run off the service loop.
    pub fn teardown_images_due(&self, now: Instant) -> bool {
        self.teardown_images.lock().is_ok_and(|pending| {
            pending
                .values()
                .any(|queued| now.saturating_duration_since(*queued) >= self.teardown_grace())
        })
    }

    /// Try the due teardown removals using the same reservation and delete as the sweep.
    pub fn remove_teardown_images(&self, now: Instant, stop: &Arc<AtomicBool>) -> Result<()> {
        let alias = crate::image_build::alias_lock(&self.builds.alias_lock_path())?;
        match alias.try_lock_shared() {
            Ok(()) => (),
            Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        if !self.teardown_images_due(now) || stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let names = self.configured_images()?;
        let configured = self.resolve_sweep_protection(&names, stop)?;
        let used = docker::sweep_reads(stop, || docker::Local.images_in_use())?;
        let ids = {
            let mut pending = self
                .teardown_images
                .lock()
                .map_err(|_| crate::Error::Invalid("teardown images lock poisoned".into()))?;
            let ids: Vec<_> = pending
                .iter()
                .filter(|(_, queued)| {
                    now.saturating_duration_since(**queued) >= self.teardown_grace()
                })
                .map(|(id, queued)| (id.clone(), *queued))
                .collect();
            for (id, _) in &ids {
                pending.remove(id);
            }
            ids
        };
        for (id, queued) in ids
            .into_iter()
            .take_while(|_| !stop.load(Ordering::Relaxed))
        {
            if used.contains(&id) {
                continue;
            }
            match self.remove_teardown_image(&id, stop, &configured) {
                Ok(false) => {
                    // Another image's short claim operation may hold the lock. Retry, but
                    // preserve a newer cleanup's grace if it queued this ID in the meantime.
                    self.teardown_images
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .entry(id)
                        .or_insert(queued);
                }
                Ok(true) => (),
                Err(error) => eprintln!("wrq: teardown could not remove image {id}: {error}"),
            }
        }
        Ok(())
    }

    fn remove_teardown_image(
        &self,
        id: &str,
        stop: &Arc<AtomicBool>,
        configured: &[String],
    ) -> Result<bool> {
        let matches = docker::sweep_reads(stop, || docker::inspect_images(&[id.to_owned()]))?;
        if let [image] = matches.as_slice() {
            if image.id == id
                && managed(image)
                && label(image, "wrq.component") == "job"
                && label(image, "wrq.image.runner") == self.instance()
                && image.repo_tags.len() <= 1
                && !protected_image(image, configured)
            {
                return self.image_claims().sweep_unclaimed(id, || {
                    // A more recent teardown may have queued this ID while we were inspecting.
                    if self
                        .teardown_images
                        .lock()
                        .is_ok_and(|pending| !pending.contains_key(id))
                    {
                        remove_by_id(id)?;
                    }
                    Ok(())
                });
            }
        }
        Ok(true)
    }

    fn sweep_pass_lock(&self) -> Result<std::fs::File> {
        crate::image_build::alias_lock(
            &self
                .builds
                .alias_lock_path()
                .with_file_name("job-image-sweep.lock"),
        )
    }

    /// Sweep unused wrq images at the supplied wall clock time. All removals are non-forced.
    pub fn sweep_images(&self, now: u64, stop: &Arc<AtomicBool>) -> Result<()> {
        self.sweep_images_with_versions(
            now,
            stop,
            None,
            None,
            Some(&Mutex::new(Some(BTreeSet::new()))),
        )
    }

    /// Sweep job images and, when launcher and rollback protection is known, runner version images.
    /// Without supplied age floors, use the runner's startup config.
    pub fn sweep_images_with_versions(
        &self,
        now: u64,
        stop: &Arc<AtomicBool>,
        versions: Option<&VersionImages>,
        ages: Option<ImageSweepAges>,
        keys: Option<&SweepBuildKeys>,
    ) -> Result<()> {
        let pass = self.sweep_pass_lock()?;
        match pass.try_lock() {
            Ok(()) => (),
            Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let started = Instant::now();
        let batch = self.config().image_inspect_batch;
        let mut images = docker::with_inventory_batch(batch, || {
            docker::sweep_reads(stop, || docker::Local.list_images())
        })?;
        images.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        let mut report = wrq_core::ImageReport {
            count: images.len() as u64,
            dangling: Some(
                images
                    .iter()
                    .filter(|image| image.repo_tags.is_empty())
                    .count() as u64,
            ),
            wrq_count: images.iter().filter(|image| managed(image)).count() as u64,
            total_bytes: image_bytes(&images),
            count_warn: self.config().image_count_warn,
            sweep_ms: now,
            ..Default::default()
        };
        let mut check = "could not list dangling images";
        let ages = ages.unwrap_or_else(|| self.configured_sweep_ages());
        let result = docker::with_inventory_batch(batch, || {
            self.sweep_observed_images(&images, stop, versions, ages, keys, &mut report, &mut check)
        });
        if result.is_ok() && !stop.load(Ordering::Relaxed) {
            if let Err(error) = prune_stale_dangling() {
                eprintln!("wrq: could not prune stale dangling images: {error}");
            }
            if let Err(error) = self.prune_image_uses(now, stop, |id| {
                images
                    .binary_search_by(|image| image.id.as_str().cmp(id))
                    .is_ok()
            }) {
                eprintln!("wrq: could not prune stale image-use rows: {error}");
            }
        }
        report.warn = report.count > report.count_warn;
        if stop.load(Ordering::Relaxed) {
            report.sweep_error = Some("sweep cancelled for runner stop".into());
        } else if result.is_err() {
            report.sweep_error = Some(check.into());
        }
        eprintln!(
            "wrq: image sweep took {:.2?}; removed {} images; {} dangling remain; kept {:?}",
            started.elapsed(),
            report.removed,
            report.dangling.unwrap_or_default(),
            report.kept
        );
        let (count, threshold) = (report.count, report.count_warn);
        let warning = {
            let mut previous = self.image_report.lock().map_err(|error| {
                crate::Error::Invalid(format!("image report lock poisoned: {error}"))
            })?;
            let warning = progress::update_streak(&mut report, previous.as_ref());
            *previous = Some(report);
            warning
        };
        if let Some(passes) = warning {
            eprintln!("wrq: image count {count} exceeds image_count_warn ({threshold}); no images removed for {passes} sweeps");
        }
        result
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "pass inventory, protections and outcomes are distinct"
    )]
    fn sweep_observed_images(
        &self,
        images: &[ImageInfo],
        stop: &Arc<AtomicBool>,
        versions: Option<&VersionImages>,
        ages: ImageSweepAges,
        keys: Option<&SweepBuildKeys>,
        report: &mut wrq_core::ImageReport,
        check: &mut &'static str,
    ) -> Result<()> {
        let (dangling, used) = docker::sweep_reads(stop, || -> Result<_> {
            let dangling = docker::Local.dangling_images()?;
            *check = "could not check images used by containers";
            Ok((dangling, docker::Local.images_in_use()?))
        })?;
        let obsolete = versions.map_or_else(BTreeSet::new, |policy| {
            policy.obsolete(images, &self.config().host)
        });
        report_dual_tags(images, &obsolete);
        *check = "could not resolve configured image references";
        let names = self.configured_images()?;
        let configured = self.resolve_sweep_protection(&names, stop)?;
        // Attempt records are inventory reads, not part of the timed removal phase.
        let verified = self.verified_dangling_images(images, &dangling, stop);
        let prefix = format!("wrq-build/{}:", self.instance());
        // Only this scheduled pass uses the cursor. It is independent of all admission guards.
        let mut after = self
            .image_sweep_after
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (before, later) =
            images.split_at(images.partition_point(|image| image.id.as_str() <= after.as_str()));
        let mut progress = progress::Pass::new(&mut after, Instant::now());
        for image in later
            .iter()
            .chain(before)
            .take_while(|_| !stop.load(Ordering::Relaxed))
        {
            let key = owned_build_key(image, &prefix);
            let untagged = image.repo_tags.is_empty();
            let old_version = obsolete.contains(&image.id);
            let protection = || {
                if image.configured(&configured) {
                    Some("configured or current image")
                } else if versions.is_some_and(|policy| {
                    policy.selected(image)
                        || (!old_version && policy.version(image, &self.config().host).is_some())
                }) {
                    Some("runner version retained")
                } else {
                    None
                }
            };
            let reason = keep_reason(image, &used, protection, || {
                old_version
                    || (untagged && dangling.contains(&image.id))
                    || (key.is_some() && eligible(image, self, report.sweep_ms, false, ages, None))
            });
            let aged_dangling = untagged
                && creation_ms(image).is_some_and(|created| {
                    report.sweep_ms.saturating_sub(created) > ages.job_secs.saturating_mul(1000)
                });
            let reason = match reason {
                Some(reason) => Some(reason),
                None if untagged && !verified.contains(image.id.as_str()) && !aged_dangling => {
                    Some("unverified provenance")
                }
                None if progress.at_limit() => Some("scheduled sweep removal limit"),
                None => {
                    *check = "could not check or update image claims and reservations";
                    self.remove_for_sweep(image, key, keys, stop, &mut progress, report)?
                }
            };
            if let Some(reason) = reason {
                *report.kept.entry(reason.into()).or_default() += 1;
            }
        }
        Ok(())
    }

    fn verified_dangling_images<'a>(
        &self,
        images: &'a [ImageInfo],
        dangling: &BTreeSet<String>,
        stop: &AtomicBool,
    ) -> BTreeSet<&'a str> {
        images
            .iter()
            .take_while(|_| !stop.load(Ordering::Relaxed))
            .filter(|image| {
                image.repo_tags.is_empty() && managed(image) && dangling.contains(&image.id)
            })
            .filter(|image| self.recorded_dangling_image(image))
            .map(|image| image.id.as_str())
            .collect()
    }

    fn recorded_dangling_image(&self, image: &ImageInfo) -> bool {
        // The label only locates the attempt record. A derivative can inherit it,
        // but it cannot inherit the exact ID recorded by the runner after create.
        let job = label(image, "wrq.image.job");
        !job.is_empty()
            && self.attempt(job).is_ok_and(|attempt| {
                attempt.id == job
                    && attempt.host == self.config().host
                    && attempt.phase == crate::Phase::Ended
                    && attempt.built_images.contains(&image.id)
            })
    }

    fn remove_for_sweep(
        &self,
        image: &ImageInfo,
        key: Option<&str>,
        keys: Option<&SweepBuildKeys>,
        stop: &Arc<AtomicBool>,
        progress: &mut progress::Pass<'_>,
        report: &mut wrq_core::ImageReport,
    ) -> Result<Option<&'static str>> {
        let keys = if let Some(key) = key {
            if let Some(keys) = keys {
                let keys = keys
                    .lock()
                    .map_err(|error| crate::Error::Invalid(error.to_string()))?;
                if keys.as_ref().is_none_or(|keys| keys.contains(key)) {
                    return Ok(Some("queued build key or unresolved keys"));
                }
                Some(keys)
            } else {
                return Ok(Some("queued build keys unavailable"));
            }
        } else {
            None
        };
        // Alias writers check the durable marker under the exclusive side of this lock.
        // Keep both registration guards only until that marker has been persisted.
        let alias = crate::image_build::alias_lock(&self.builds.alias_lock_path())?;
        match alias.try_lock_shared() {
            Ok(()) => (),
            Err(std::fs::TryLockError::WouldBlock) => {
                return Ok(Some("alias lookup or publication busy"))
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let mut reason = Some("claimed, reserved or busy");
        self.image_claims()
            .sweep_unclaimed_guarded(&image.id, (keys, alias), || {
                if progress.at_limit() {
                    reason = Some("scheduled sweep removal limit");
                    return Ok(());
                }
                progress.attempted(&image.id);
                let inspected = docker::sweep_reads(stop, || {
                    docker::inspect_images(std::slice::from_ref(&image.id))
                });
                if !inspected.is_ok_and(|images| {
                    images.first().is_some_and(|current| {
                        current.id == image.id
                            && current.repo_tags == image.repo_tags
                            && current.repo_digests == image.repo_digests
                    })
                }) {
                    reason = Some("image changed or inspection unavailable");
                    return Ok(());
                }
                match remove_by_id(&image.id) {
                    Ok(()) => {
                        progress::removed(report, image);
                        reason = None;
                        Ok(())
                    }
                    Err(error) if docker::image_removal_refused(&error) => {
                        reason = Some("removal refused by the engine");
                        Ok(())
                    }
                    Err(error) => {
                        reason = Some("removal not confirmed by the engine");
                        Err(error)
                    }
                }
            })?;
        Ok(reason)
    }
}

fn managed(image: &ImageInfo) -> bool {
    label(image, "wrq.managed") == "true"
}

fn check_cleanup_stop(stop: &AtomicBool) -> Result<()> {
    if stop.load(Ordering::Relaxed) {
        return Err(crate::Error::Invalid(
            "job image cleanup interrupted by runner stop".into(),
        ));
    }
    Ok(())
}

fn newest_first(image: &ImageInfo) -> std::cmp::Reverse<Option<u64>> {
    std::cmp::Reverse(creation_ms(image).or_else(|| crate::image_inventory::created(image)))
}

fn image_bytes<'a>(images: impl IntoIterator<Item = &'a ImageInfo>) -> u64 {
    images
        .into_iter()
        .fold(0, |sum, image| sum.saturating_add(image.size))
}

fn preview(candidates: &[ImageInfo], kept: &BTreeMap<&str, usize>) -> ImagePrunePreview {
    let bytes = image_bytes(candidates);
    let mut text = format!(
        "Would remove {} images (estimated {bytes} bytes, including shared layers).\n",
        candidates.len()
    );
    for (edge, image) in [
        ("Newest", candidates.first()),
        ("Oldest", candidates.last()),
    ] {
        if let Some(image) = image {
            let created = image
                .created
                .as_deref()
                .unwrap_or_else(|| label(image, "wrq.created"));
            let _written = writeln!(
                text,
                "{edge}: {} {} ({created})",
                image.id,
                image.repo_tags.join(", ")
            );
        }
    }
    let _written = writeln!(text, "Keeping {} images:", kept.values().sum::<usize>());
    for (reason, count) in kept {
        let _written = writeln!(text, "  {count}: {reason}");
    }
    ImagePrunePreview {
        would_remove: candidates.len(),
        keep: kept.values().sum(),
        bytes,
        text,
    }
}
