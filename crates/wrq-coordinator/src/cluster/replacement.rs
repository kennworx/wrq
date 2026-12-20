//! A fresh model attempt from the inputs of a failed resume.
use crate::{Coordinator, Job, Store, Submission};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{fs::File, io::Read};
use wrq_core::Size;
use wrq_runner::{PauseKind, Phase};

impl Job {
    pub(crate) fn smaller_size(&self) -> Option<Size> {
        match self.size {
            Some(Size::Big) => Some(Size::Medium),
            Some(Size::Medium) => Some(Size::Small),
            _ => None,
        }
    }

    pub(crate) fn replacement_inputs(&self) -> Result<(&wrq_core::TlaInput, File)> {
        ensure!(
            self.phase == Phase::Ended || self.pause_kind() == Some(PauseKind::ResumeFailed),
            "job is neither ended nor paused after a failed resume"
        );
        ensure!(
            !self.host_lost_cpu_hold,
            "host lost: waiting for the runner's cleanup proof before resubmission"
        );
        crate::coordinator::valid_id(&self.id)?;
        let tla = self
            .tla
            .as_ref()
            .filter(|_| self.saved_selection().is_some())
            .context("stored model declaration or selection is unavailable")?;
        let archive = File::open(self.tree.with_extension("tar.gz"))
            .context("stored model archive is unavailable")?;
        ensure!(
            archive.metadata()?.is_file() && self.tree.is_dir(),
            "stored model input tree or archive is unavailable"
        );
        Ok((tla, archive))
    }
}

impl<S: Store> Coordinator<S> {
    pub(crate) fn replace_model(&mut self, job: &Job, size: Size, now: u64) -> Result<(Job, bool)> {
        let (tla, input) = job.replacement_inputs().map_err(|error| {
            let age = now.saturating_sub(job.submitted_ms) / 1000;
            let retention = self.state.ledger.config().retention.archives;
            anyhow::anyhow!(
                "{error:#} (job submitted {age}s ago; retention.archives = {retention}s)"
            )
        })?;
        ensure!(
            job.smaller_size().is_some_and(|smaller| size <= smaller),
            "replacement requires a smaller size"
        );
        let mut tla = tla.clone();
        tla.size = Some(size);
        let mut archive = Vec::new();
        input
            .take(self.limits.compressed.saturating_add(1))
            .read_to_end(&mut archive)?;
        ensure!(
            archive.len() as u64 <= self.limits.compressed,
            "archive exceeds compressed size cap"
        );
        let submission = Submission {
            id: job.id.clone(),
            source: job.source.clone(),
            name: job.name.clone(),
            job_file: job.job_file.clone(),
            rerun_on_loss: job.rerun_on_loss,
            critical: job.critical,
            no_cache: false,
            args: job.args.clone(),
            archive: STANDARD.encode(archive),
            lease: None,
            lease_window_ms: None,
            tla: Some(tla),
            expect_source_sha256: None,
        };
        self.submit_input(
            &submission,
            now,
            crate::submit::Intake::Replacement(job.tree.clone()),
        )
    }
}
