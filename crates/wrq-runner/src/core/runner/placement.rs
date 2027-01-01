//! Prepared placement launch and start confirmation.
//! Durable receipts fence delayed starts and distinguish preparation from execution.

use super::{
    boot_id, fs, io, phase_mark, valid_id, Attempt, Duration, Error, Instant, PathBuf, Phase,
    PlacementPreparation, Result, RunRequest, Runner, StartMode, UnixMillis,
};
use crate::snapshot_db;

impl Runner {
    /// Prepare an ordinary container attempt without starting its containers or using a lease.
    /// The caller serializes this with other mutations for the same attempt. A repeated request
    /// returns its saved preparation or settles an interrupted create without issuing it again.
    pub fn prepare_placement(&self, request: RunRequest<'_>, until_ms: u64) -> Result<Attempt> {
        valid_id(request.id)?;
        if self.has_attempt(request.id)? || crate::expired::contains(&self.root, request.id)? {
            let attempt = self.recover_attempt(request.id)?;
            return match attempt.placement_preparation {
                None => Err(Error::Invalid(
                    "attempt was not made by placement preparation".into(),
                )),
                Some(PlacementPreparation::Preparing) if !attempt.cleaned => self.poll(request.id),
                Some(_) => Ok(attempt),
            };
        }
        let until = UnixMillis::from_millis(until_ms);
        if crate::clock::now_unix() >= until {
            return Err(Error::Invalid("placement preparation expired".into()));
        }
        if request.job.tools && request.job.image.is_some() {
            return Err(Error::Invalid(
                "placement preparation does not support a foreign-tools probe".into(),
            ));
        }
        self.start_inner(
            request,
            None,
            (&[], false, false),
            None,
            StartMode::PreparePlacement(until),
            || Ok(()),
        )
    }

    /// Whether preparation can preserve the specified Compose pull policy with a local create.
    #[must_use]
    pub fn placement_preflight_policy(policy: Option<&str>) -> bool {
        matches!(policy, None | Some("missing" | "if_not_present" | "never"))
    }

    /// Whether the saved attempt completed placement preparation and has not been launched.
    #[must_use]
    pub fn placement_prepared(attempt: &Attempt) -> bool {
        attempt.phase == Phase::Queued
            && attempt.started_ms == 0
            && attempt.placement_preparation == Some(PlacementPreparation::Prepared)
    }

    /// Whether the bound runner durably cancelled a preparation before starting it.
    #[must_use]
    pub fn placement_cancelled_before_launch(attempt: &Attempt) -> bool {
        attempt.placement_preparation.is_some()
            && attempt.started_ms == 0
            && attempt.phase == Phase::Ended
            && attempt.cleaned
            && attempt.outcome == Some(crate::Outcome::Cancelled)
    }

    /// Authorize execution of an already prepared attempt under the caller's attempt lock.
    /// Persist the launch transition before Compose start so it cannot be repeated on recovery.
    pub fn launch_placement(&self, id: &str, instance: &str, deadline_ms: u64) -> Result<Attempt> {
        let mut attempt = self.recover_attempt(id).map_err(|error| match error {
            Error::Io(ref io) if io.kind() == std::io::ErrorKind::NotFound => {
                Error::Invalid("attempt is not prepared".into())
            }
            _ => error,
        })?;
        if attempt.placement_prepare_until_ms.is_some() && attempt.started_ms != 0 {
            return self.confirm_launch_receipt(&attempt).map(|()| attempt);
        }
        let Some(containers) = attempt
            .container_identities
            .as_ref()
            .filter(|_| Self::placement_prepared(&attempt))
        else {
            return Err(Error::Invalid("attempt is not prepared".into()));
        };
        if attempt.boot_id != boot_id()?
            || attempt
                .placement_prepare_until_ms
                .is_some_and(|until| crate::clock::now_unix() >= until)
        {
            return self.cancel(id);
        }
        self.install_placement_grant(id, instance, deadline_ms, false)?;
        attempt.placement_preparation = None;
        attempt.started_ms = crate::clock::now_unix().as_millis();
        self.save(&attempt)?;
        match self.launch_created(
            &attempt,
            containers.iter().map(|container| container.id.as_str()),
            true,
        ) {
            Ok(()) => {
                attempt.phase = Phase::Running;
                self.save(&attempt)?;
            }
            Err(error) => self.end_failed_start(&mut attempt, &error, true)?,
        }
        self.confirm_launch_receipt(&attempt).map(|()| attempt)
    }

    /// Remove a never-launched preparation under the attempt lock. A settled create must
    /// have no resources left before it can release the origin's lost-capacity hold.
    pub fn discard_unlaunched_placement(&self, id: &str) -> Result<bool> {
        match self.recover_attempt(id) {
            Ok(attempt) if attempt.placement_preparation.is_some() && attempt.started_ms == 0 => {
                if attempt.cleaned {
                    Ok(true)
                } else {
                    Ok(self.cancel(id)?.cleaned)
                }
            }
            Ok(_) => Ok(true),
            Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error),
        }
    }

    /// Where the runner service stages a receipt under the attempt lock.
    pub(crate) fn staged_start_confirmation(&self, id: &str) -> PathBuf {
        self.root
            .join(format!("start-confirm-deadline-{id}.sqlite"))
    }

    pub(super) fn start_confirmation_path(&self, id: &str) -> PathBuf {
        self.directory(id).join("start-confirm-deadline.sqlite")
    }

    pub(crate) fn install_start_confirmation(&self, id: &str) -> Result<()> {
        let staged = self.staged_start_confirmation(id);
        match fs::rename(&staged, self.start_confirmation_path(id)) {
            Ok(()) => {
                fs::File::open(self.directory(id))?.sync_all()?;
                fs::File::open(&self.root)?.sync_all()?;
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && !staged.try_exists()? => {
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Save the launch window against a monotonic clock before preparation can begin.
    /// The caller holds the attempt lock. A repeated request cannot renew an existing receipt.
    pub fn stage_start_confirmation(
        &self,
        id: &str,
        received: Instant,
        seconds: u64,
    ) -> Result<()> {
        valid_id(id)?;
        let path = self.staged_start_confirmation(id);
        if self.start_confirmation_path(id).try_exists()? || path.try_exists()? {
            return Ok(());
        }
        let (process, origin) = &self.start_clock;
        let expires = received
            .saturating_duration_since(*origin)
            .saturating_add(Duration::from_secs(seconds));
        snapshot_db::publish_noclobber(&path, |db| {
            db.execute_batch(
                "CREATE TABLE start_confirmation (
                    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                    attempt TEXT NOT NULL, process TEXT NOT NULL, expires_secs INTEGER NOT NULL,
                    expires_nanos INTEGER NOT NULL CHECK(expires_nanos BETWEEN 0 AND 999999999)
                 ) STRICT;",
            )?;
            db.execute(
                "INSERT INTO start_confirmation VALUES(1,?1,?2,?3,?4)",
                rusqlite::params![
                    id,
                    process,
                    expires.as_secs().cast_signed(),
                    expires.subsec_nanos()
                ],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    pub(crate) fn check_start_confirmation(&self, id: &str) -> Result<()> {
        let (process, origin) = &self.start_clock;
        let receipt = snapshot_db::load(&self.start_confirmation_path(id), |db| {
            db.query_row(
                "SELECT process=?1, expires_secs, expires_nanos FROM start_confirmation
                 WHERE singleton=1 AND attempt=?2 AND expires_nanos BETWEEN 0 AND 999999999",
                rusqlite::params![process, id],
                |row| {
                    Ok((
                        row.get::<_, bool>(0)?,
                        Duration::new(row.get::<_, i64>(1)?.cast_unsigned(), row.get(2)?),
                    ))
                },
            )
        });
        let (same_process, expires) = match receipt {
            Ok(receipt) => receipt,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        if !same_process || origin.elapsed() >= expires {
            return Err(Error::Invalid(
                "start confirmation window elapsed or receipt lost on restart".into(),
            ));
        }
        Ok(())
    }

    /// Check the original receipt before confirming a running launch, including on replay.
    /// Recovery and close may still inspect a live attempt whose receipt no longer permits confirmation.
    pub fn confirm_launch_receipt(&self, attempt: &Attempt) -> Result<()> {
        if attempt.phase == Phase::Running {
            // A slow launch can leave a live attempt even when we cannot return confirmation.
            self.check_start_confirmation(&attempt.id)?;
        }
        Ok(())
    }

    /// Verify that the exact main container is alive, not just its saved attempt phase.
    pub fn start_is_live(&self, attempt: &Attempt) -> Result<bool> {
        Ok(self.inspect(&attempt.id)?.iter().any(|container| {
            attempt.main_container_id.as_deref() == Some(container.id.as_str())
                && container.state.running
        }))
    }

    pub(super) fn launch_created<'a>(
        &self,
        attempt: &Attempt,
        ids: impl Iterator<Item = &'a str>,
        leased: bool,
    ) -> Result<()> {
        // Compose start does not create anything. Expiry can remove all it could start.
        let image_use = self.begin_compose_image_use()?.and_then(|scope| {
            self.prepare_launch_image_use(attempt)
                .map(|evidence| (scope, evidence))
        });
        self.sampled.start(&attempt.id);
        self.check_placement_launch(&attempt.id, leased)?;
        self.check_start_confirmation(&attempt.id)?;
        let begin = crate::clock::now_unix();
        phase_mark(&attempt.id, "container_start_begin", begin);
        self.compose(attempt, &["start", &attempt.service])?;
        let end = crate::clock::now_unix();
        phase_mark(&attempt.id, "container_start_end", end);
        if let Some((scope, evidence)) = image_use {
            self.capture_launch_image_use(scope, attempt, evidence, begin, end);
        }
        for id in ids {
            self.waiters.start(&attempt.id, id);
        }
        Ok(())
    }
}
