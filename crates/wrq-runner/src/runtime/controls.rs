//! Operator controls on a running attempt: freeze (`docker pause`), unfreeze (`docker unpause`)
//! and a request for the supervisor to stop at its next checkpoint. Each is idempotent, so a
//! caller that did not see the reply can repeat it.

use crate::{
    ci_control::{CiContainerControl, ForgejoControl},
    clock::now_unix,
    docker,
    model::{Attempt, FreezeIntent, Phase},
    runner::{Result, Runner},
};
use std::fs;

/// The file in the supervisor's state directory that asks it to stop at the next checkpoint.
pub(crate) const PAUSE_REQUEST: &str = "pause.request";

impl Runner {
    /// Pause the attempt's containers, or let them run again. An ended attempt is unchanged. A
    /// frozen attempt keeps its memory and uses no CPU. Container job timeouts exclude freezes.
    pub fn set_frozen(&self, id: &str, frozen: bool) -> Result<Attempt> {
        let mut attempt = self.attempt(id)?;
        if frozen && !attempt.frozen && attempt.forgejo_cleanup.is_some() {
            // one-job can time out or exit before it starts any task containers.
            attempt = self.poll(id)?;
        }
        if attempt.phase == Phase::Ended {
            return Ok(attempt);
        }
        if attempt.expectation.is_none() {
            self.transition_freeze(&mut attempt, frozen)?;
        } else {
            self.switch(&attempt, frozen)?;
            attempt.frozen = frozen;
            self.save(&attempt)?;
        }
        attempt.unfreeze_ack = !frozen;
        Ok(attempt)
    }

    /// Fence delayed pool load controls. Only the first request based on a given
    /// observation can act; the others return the current attempt for reconciliation.
    pub fn set_load_frozen(&self, id: &str, frozen: bool, revision: u64) -> Result<Attempt> {
        let mut attempt = self.attempt(id)?;
        if attempt.phase == Phase::Ended
            || attempt.overload_freeze.control_revision.unwrap_or(0) != revision
        {
            return Ok(attempt);
        }
        let next = revision
            .checked_add(1)
            .ok_or_else(|| crate::Error::Invalid("load control revision exhausted".into()))?;
        attempt.overload_freeze.control_revision = Some(next);
        self.save(&attempt)?;
        self.set_frozen(id, frozen)
    }

    /// Ask the supervisor to stop at its next checkpoint, as it does at its time cap. The attempt
    /// then ends `paused` with that checkpoint, and `wrq tla resume` continues it.
    pub fn request_pause(&self, id: &str) -> Result<Attempt> {
        let mut attempt = self.attempt(id)?;
        if attempt.phase == Phase::Ended || attempt.pause_requested {
            return Ok(attempt);
        }
        let main = self
            .inspect(id)?
            .into_iter()
            .find(|c| c.config.labels.get("com.docker.compose.service") == Some(&attempt.service))
            .ok_or_else(|| crate::Error::Invalid("attempt has no main container".into()))?;
        let local = self.directory(id).join(PAUSE_REQUEST);
        fs::write(&local, "")?;
        let target = format!("{}:/job/state/{PAUSE_REQUEST}", main.id);
        docker::command(&docker::words(&["cp", &local.to_string_lossy(), &target]))?;
        attempt.pause_requested = true;
        self.save(&attempt)?;
        Ok(attempt)
    }

    /// Run the paused containers again before a stop, which a paused container does not answer.
    pub(crate) fn thaw(&self, attempt: &mut Attempt) -> Result<()> {
        if attempt.expectation.is_none() && attempt.frozen {
            return self.transition_freeze(attempt, false);
        }
        self.switch(attempt, false)?;
        attempt.frozen = false;
        Ok(())
    }

    fn transition_freeze(&self, attempt: &mut Attempt, frozen: bool) -> Result<()> {
        if frozen {
            self.reconcile_freeze(attempt)?;
        }
        if attempt.frozen != frozen || (!frozen && attempt.freeze_intent.is_some()) {
            attempt.freeze_intent = Some(FreezeIntent {
                frozen,
                at_ms: now_unix(),
            });
            self.save(attempt)?;
            self.reconcile_freeze(attempt)?;
        }
        Ok(())
    }

    pub(crate) fn reconcile_freeze(&self, attempt: &mut Attempt) -> Result<()> {
        if let Some(intent) = attempt.freeze_intent {
            let Some(already_applied) = self.switch(attempt, intent.frozen)? else {
                // No running or paused task yet; retry without backdating frozen time.
                attempt.freeze_intent = None;
                return self.save(attempt);
            };
            // Docker reports state, not a transition timestamp. Backdate only when the
            // main service already moved: a sidecar cannot set the timeout clock.
            let at = if already_applied {
                intent.at_ms
            } else {
                now_unix()
            };
            let clock = &mut attempt.overload_freeze;
            if intent.frozen {
                clock.since_ms = Some(at.as_millis());
            } else {
                clock.close(at);
                clock.last_unfreeze_ms = Some(at.as_millis());
            }
            attempt.frozen = intent.frozen;
            attempt.freeze_intent = None;
            self.save(attempt)?;
        } else if attempt.overload_freeze.since_ms.is_some() {
            self.switch(attempt, true)?;
        }
        Ok(())
    }

    fn switch(&self, attempt: &Attempt, frozen: bool) -> Result<Option<bool>> {
        if attempt.forgejo_cleanup.is_some() {
            // Keep one-job alive to report the Forgejo task's state during the pause.
            let control = ForgejoControl::new(self.instance(), &attempt.host);
            if frozen {
                return Ok(control.freeze(&attempt.id)?.then_some(true));
            }
            control.unfreeze(&attempt.id)?;
            return Ok(Some(false));
        }
        let (from, to, verb) = if frozen {
            ("running", "paused", "pause")
        } else {
            ("paused", "running", "unpause")
        };
        let containers = self.inspect(&attempt.id)?;
        let already_applied = containers.iter().any(|c| {
            // The main may have resumed and exited before the runner could save the thaw.
            crate::lifecycle::is_main(attempt, c)
                && (c.state.status == to
                    || (!frozen
                        && matches!(c.state.status.as_str(), "exited" | "dead" | "stopped")))
        });
        let ids: Vec<_> = containers
            .into_iter()
            .filter(|c| c.state.status == from)
            .map(|c| c.id)
            .collect();
        if !ids.is_empty() {
            let mut args = docker::words(&[verb]);
            args.extend(ids);
            docker::command(&args)?;
        }
        Ok(Some(already_applied))
    }
}
