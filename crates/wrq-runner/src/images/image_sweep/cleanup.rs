//! Explicit job-image cleanup and delayed teardown.
//! Rechecks protected images and claims before reserving and removing each candidate.

use super::{
    check_cleanup_stop, creation_time, docker, eligible, keep_reason, label, managed,
    protected_image, remove_by_id, remove_ids, runner_image, sweep_inventory, Arc, AtomicBool,
    BTreeMap, BTreeSet, Docker, Duration, ImageInfo, ImagePrunePreview, ImageSweepAges, Instant,
    Ordering, Result, Runner, UnixMillis,
};
use std::fmt::Write as _;

impl Runner {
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
        let (candidates, kept) = self.job_image_candidates(
            UnixMillis::from_millis(now),
            min_age.map(Duration::from_secs),
            stop,
            ages,
            &configured,
        )?;
        Ok(preview(&candidates, &kept))
    }

    fn job_image_candidates(
        &self,
        now: UnixMillis,
        min_age: Option<Duration>,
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
        let (candidates, kept) = self.job_image_candidates(
            UnixMillis::from_millis(now),
            min_age.map(Duration::from_secs),
            stop,
            ages,
            &configured,
        )?;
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

    pub(super) fn clean_job_image_batch(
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
        let was_empty = pending.is_empty();
        pending.extend(ids.map(|id| (id, queued)));
        if was_empty && !pending.is_empty() {
            drop(pending);
            self.waiters.wake_service();
        }
    }

    pub(super) fn teardown_grace(&self) -> Duration {
        Duration::from_secs(self.config().image_teardown_grace_secs)
    }

    /// Time until the oldest pending image leaves its teardown grace period.
    #[must_use]
    pub fn teardown_images_in(&self, now: Instant) -> Duration {
        self.teardown_images
            .lock()
            .ok()
            .and_then(|pending| pending.values().min().copied())
            .map_or(Duration::MAX, |queued| {
                self.teardown_grace()
                    .saturating_sub(now.saturating_duration_since(queued))
            })
    }

    /// Whether the runner has prepared image cleanup ready to run off the service loop.
    pub fn teardown_images_due(&self, now: Instant) -> bool {
        self.teardown_images_in(now).is_zero()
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

    pub(super) fn remove_teardown_image(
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
}

pub(super) fn newest_first(image: &ImageInfo) -> std::cmp::Reverse<Option<UnixMillis>> {
    std::cmp::Reverse(creation_time(image).or_else(|| crate::image_inventory::created(image)))
}

pub(super) fn image_bytes<'a>(images: impl IntoIterator<Item = &'a ImageInfo>) -> u64 {
    images
        .into_iter()
        .fold(0, |sum, image| sum.saturating_add(image.size))
}

pub(super) fn preview(candidates: &[ImageInfo], kept: &BTreeMap<&str, usize>) -> ImagePrunePreview {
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
