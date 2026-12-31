//! Bounded model cap inspection and stopping.
//! Preserves the first stop request while reconciling delayed engine replies.

use super::{
    boot_id, decide, docker, exited_before_cap_stop, is_main, logs, now, Attempt, Container,
    Duration, Outcome, Pause, PauseKind, Phase, Result, Round, Runner,
};

impl Runner {
    pub(super) fn inspect_cap_poll(
        &self,
        attempt: &mut Attempt,
        round: &Round,
        detailed: bool,
    ) -> Result<Option<(Vec<Container>, Option<&'static str>)>> {
        let started = attempt.started_ms != 0;
        let note = (started && attempt.forgejo_cleanup.is_none())
            .then(|| self.note_for_poll(&attempt.id))
            .flatten()
            .map(|note| note.container_id);
        let round = round.clone();
        let id = attempt.id.clone();
        let instance = self.instance.clone();
        let host = self.config.host.clone();
        let result = self.cap_inspect(attempt, move || {
            if let Some(note) = note {
                if let docker::Seen::Present(container) = docker::inspect_one(&note) {
                    if !container.state.running {
                        return Ok((vec![container], Some("note")));
                    }
                }
            }
            if started {
                let containers = round.containers_of(&id, detailed);
                if !containers.is_empty() {
                    return Ok((containers, None));
                }
            }
            let ids = docker::owned_ids(&docker::Local, "container", &instance, &host, Some(&id))
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            docker::inspect(&ids)
                .map(|containers| (containers, None))
                .map_err(|error| std::io::Error::other(error.to_string()))
        })?;
        Ok(result.map(|(mut containers, source)| {
            self.oom
                .observe(&self.directory(&attempt.id), &mut containers);
            (containers, source)
        }))
    }

    pub(super) fn cap_inspect<T: Send + 'static>(
        &self,
        attempt: &mut Attempt,
        call: impl FnOnce() -> std::io::Result<T> + Send + 'static,
    ) -> Result<Option<T>> {
        self.cap_call(attempt, "inspect", self.config.docker_call_deadline, call)
    }

    pub(super) fn cap_call<T: Send + 'static>(
        &self,
        attempt: &mut Attempt,
        operation: &str,
        deadline: Duration,
        call: impl FnOnce() -> std::io::Result<T> + Send + 'static,
    ) -> Result<Option<T>> {
        match crate::bounded::call_with_deadline(deadline, move || {
            docker::set_cap_deadline(deadline);
            call()
        }) {
            Ok(containers) => Ok(Some(containers)),
            Err(error) => {
                let detail = match error {
                    crate::bounded::CallFailed::TimedOut => format!("timed out after {deadline:?}"),
                    crate::bounded::CallFailed::Failed(error) => format!("failed: {error}"),
                };
                logs::append(
                    attempt,
                    vec![logs::LogLine {
                        sequence: 0,
                        newline: true,
                        timestamp_ms: now(),
                        service: "wrq".into(),
                        stream: logs::Stream::Marker,
                        text: format!("docker {operation} {detail}, retrying next poll"),
                    }],
                    0,
                    0,
                    self.config.log_cap,
                )?;
                self.save(attempt)?;
                Ok(None)
            }
        }
    }

    pub(super) fn cap_stop_command(
        &self,
        attempt: &mut Attempt,
        args: Vec<String>,
    ) -> Result<bool> {
        // Docker stop may legitimately wait the whole grace before killing the container.
        let deadline = self
            .config
            .stop_grace
            .saturating_add(self.config.docker_call_deadline);
        Ok(self
            .cap_call(attempt, "stop", deadline, move || {
                docker::command(&args).map_err(|error| std::io::Error::other(error.to_string()))
            })?
            .is_some())
    }

    pub(super) fn inspect_legacy_cap(
        &self,
        attempt: &mut Attempt,
    ) -> Result<Option<Vec<Container>>> {
        let identities = attempt
            .container_identities
            .as_ref()
            .filter(|_| attempt.started_ms != 0);
        let ids = if let Some(identities) = identities {
            identities
                .iter()
                .map(|identity| identity.id.clone())
                .collect()
        } else {
            let id = attempt.id.clone();
            let instance = self.instance.clone();
            let host = self.config.host.clone();
            let Some(ids) = self.cap_inspect(attempt, move || {
                docker::owned_ids(&docker::Local, "container", &instance, &host, Some(&id))
                    .map_err(|error| std::io::Error::other(error.to_string()))
            })?
            else {
                return Ok(None);
            };
            ids
        };
        let containers = self.cap_inspect(attempt, move || {
            docker::inspect(&ids).map_err(|error| std::io::Error::other(error.to_string()))
        })?;
        Ok(containers.map(|mut containers| {
            self.oom
                .observe(&self.directory(&attempt.id), &mut containers);
            containers
        }))
    }

    pub(super) fn stop_saved_cap(&self, attempt: &mut Attempt) -> Result<bool> {
        if let Some(
            reason @ Outcome::Paused(Pause {
                kind: PauseKind::Cap,
                ..
            }),
        ) = attempt.stop_reason.clone()
        {
            self.stop(attempt, reason)?;
            return Ok(true);
        }
        if attempt.phase == Phase::Running
            && attempt.expectation.is_some()
            && attempt.started_ms != 0
            && attempt.stop_reason.is_none()
            && boot_id()? == attempt.boot_id
        {
            if let Some(reason) = self.timeout_backstop(attempt)? {
                self.stop(attempt, reason)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn recover_cap_observation(
        &self,
        attempt: &mut Attempt,
        containers: &[Container],
    ) -> Result<()> {
        if attempt.started_ms == 0 {
            if let Some(started) = containers
                .iter()
                .find(|c| is_main(attempt, c))
                .and_then(|c| chrono::DateTime::parse_from_rfc3339(&c.state.started_at).ok())
                .and_then(|time| u64::try_from(time.timestamp_millis()).ok())
                .filter(|&started| started > 0)
            {
                attempt.started_ms = started;
                self.save(attempt)?;
            }
        }
        Ok(())
    }

    pub(super) fn stop_pending_attempt(&self, attempt: &mut Attempt) -> Result<bool> {
        let stop = match attempt.stop_reason.clone() {
            Some(reason) => Some(reason),
            None => self.timeout_backstop(attempt)?,
        };
        if let Some(reason) = stop {
            self.stop(attempt, reason)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn cap_unpause(&self, attempt: &mut Attempt, ids: &[String]) -> Result<bool> {
        if ids.is_empty() {
            return Ok(true);
        }
        let mut args = docker::words(&["unpause"]);
        args.extend_from_slice(ids);
        Ok(self
            .cap_call(
                attempt,
                "unpause",
                self.config.docker_call_deadline,
                move || {
                    docker::command(&args).map_err(|error| std::io::Error::other(error.to_string()))
                },
            )?
            .is_some())
    }

    pub(super) fn unpause_for_cap_stop(
        &self,
        attempt: &mut Attempt,
        ids: &[String],
    ) -> Result<bool> {
        if !attempt.frozen || ids.is_empty() {
            return Ok(true);
        }
        let recorded = ids.to_vec();
        let Some(paused) = self.cap_inspect(attempt, move || {
            let mut paused = Vec::new();
            for id in recorded {
                match docker::inspect_one(&id) {
                    docker::Seen::Present(container) if container.state.status == "paused" => {
                        paused.push(id)
                    }
                    docker::Seen::Present(_) | docker::Seen::Absent { confirmed: true } => {}
                    docker::Seen::Absent { confirmed: false } => {
                        return Err(std::io::Error::other("container absence unconfirmed"))
                    }
                    docker::Seen::Unknown(error) => {
                        return Err(std::io::Error::other(error.to_string()))
                    }
                }
            }
            Ok(paused)
        })?
        else {
            return Ok(false);
        };
        if !self.cap_unpause(attempt, &paused)? {
            return Ok(false);
        }
        attempt.frozen = false;
        self.save(attempt)?;
        Ok(true)
    }

    pub(super) fn stop_recorded_cap(
        &self,
        attempt: &mut Attempt,
        reason: Outcome,
        ids: &[String],
    ) -> Result<()> {
        let requested = *attempt
            .cap_stop_requested_ms
            .get_or_insert_with(crate::clock::now_unix);
        self.save(attempt)?;
        if !self.unpause_for_cap_stop(attempt, ids)? {
            return Ok(());
        }
        if !ids.is_empty() {
            let mut args = docker::words(&[
                "stop",
                "--time",
                &self.config.stop_grace.as_secs().to_string(),
            ]);
            args.extend_from_slice(ids);
            if !self.cap_stop_command(attempt, args)? {
                if !attempt.log.last().is_some_and(|line| {
                    line.text.to_ascii_lowercase().contains("no such container")
                }) {
                    return Ok(());
                }
                let id = attempt.id.clone();
                let instance = self.instance.clone();
                let host = self.config.host.clone();
                let Some(present) = self.cap_inspect(attempt, move || {
                    docker::owned_ids(&docker::Local, "container", &instance, &host, Some(&id))
                        .map_err(|error| std::io::Error::other(error.to_string()))
                })?
                else {
                    return Ok(());
                };
                let remaining: Vec<String> = ids
                    .iter()
                    .filter(|id| present.contains(id))
                    .cloned()
                    .collect();
                if remaining.len() == ids.len() {
                    return Ok(());
                }
                if let Some(identities) = &mut attempt.container_identities {
                    identities.retain(|identity| remaining.contains(&identity.id));
                }
                self.save(attempt)?;
                return self.stop_recorded_cap(attempt, reason, &remaining);
            }
        }
        let ids = ids.to_vec();
        let Some(containers) = self.cap_inspect(attempt, move || {
            docker::inspect(&ids).map_err(|error| std::io::Error::other(error.to_string()))
        })?
        else {
            return Ok(());
        };
        let exited = containers
            .iter()
            .find(|c| is_main(attempt, c))
            .is_some_and(|main| exited_before_cap_stop(main, requested));
        if exited {
            attempt.stop_reason = None;
            if let Some(outcome) = decide(attempt, &containers, false) {
                self.save(attempt)?;
                return self.complete(attempt, &containers, outcome);
            }
            attempt.stop_reason = Some(reason.clone());
        }
        self.complete(attempt, &containers, reason)
    }
}
