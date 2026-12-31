//! Acknowledged engine bindings outlive job rows and are removed only on runner proof.
use crate::{
    image_fence::{read, record},
    runner_image_fence::{BIND, RELEASE_KNOWN, RESERVE_BOUND},
    runner_transport::{RunnerReply, RunnerRequest, Runners},
};
use crate::{Manager, Store};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use wrq_core::UnixMillis;

#[derive(Clone, Deserialize, Serialize)]
struct Reservation {
    epochs: BTreeMap<String, String>,
    #[serde(default)]
    unconfirmed: bool,
}

struct Intake {
    attempt: String,
    binding: Reservation,
    stage: &'static str,
}

#[derive(Default)]
pub(crate) struct PoolFence {
    entries: Arc<BTreeMap<String, Reservation>>,
    last: Option<(String, String)>,
    retry_at: Option<Instant>,
    intake: Option<Intake>,
    call: Option<thread::JoinHandle<bool>>,
}

pub(crate) const RELEASE_TASK: &str = "%image-release";
const JOURNAL: &str = "pool-image-intake.json";

impl PoolFence {
    pub(crate) fn load(root: &Path) -> Result<Self> {
        Ok(Self {
            entries: Arc::new(read(&root.join(JOURNAL))?.unwrap_or_default()),
            ..Self::default()
        })
    }

    pub(crate) fn token(&self, attempt: &str, host: &str) -> Option<&str> {
        token(&self.entries, attempt, host)
    }

    pub(crate) fn bindings(&self) -> impl Fn(&str, &str) -> Option<String> + use<> {
        let entries = self.entries.clone();
        move |attempt, host| token(&entries, attempt, host).map(str::to_owned)
    }

    /// Start establishing a reservation before accepting the job.
    pub(crate) fn begin(
        &mut self,
        attempt: &str,
        hosts: BTreeSet<String>,
        remotes: &Runners,
    ) -> Result<()> {
        ensure!(
            self.intake.is_none() && self.call.is_none(),
            "pool image intake busy; retry"
        );
        ensure!(
            !self.entries.contains_key(attempt),
            "previous image reservation still held; retry"
        );
        ensure!(
            !hosts.is_empty() && hosts.iter().all(|host| remotes.contains_key(host)),
            "pool runner missing; retry"
        );
        let intake = Intake {
            attempt: attempt.into(),
            binding: Reservation {
                epochs: hosts
                    .into_iter()
                    .map(|host| (host, uuid::Uuid::new_v4().simple().to_string()))
                    .collect(),
                unconfirmed: true,
            },
            stage: BIND,
        };
        self.call = Some(batch(&intake, remotes));
        self.intake = Some(intake);
        Ok(())
    }

    /// End intake after committing a job row or abandoning the request. Without a live row,
    /// release still needs runner proof.
    pub(crate) fn finish(&mut self, attempt: &str) {
        if self.intake.as_ref().is_some_and(|i| i.attempt == attempt) {
            self.intake = None;
        }
    }

    pub(crate) fn progress(&mut self, root: &Path, remotes: &Runners) -> Result<()> {
        if !self
            .call
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
        {
            return Ok(());
        }
        let ok = self
            .call
            .take()
            .expect("finished intake call")
            .join()
            .unwrap_or(false);
        let Some(intake) = &mut self.intake else {
            return Ok(());
        };
        if !ok {
            self.intake = None;
        } else if intake.stage == BIND {
            let mut next = self.entries.as_ref().clone();
            next.insert(intake.attempt.clone(), intake.binding.clone());
            record(&root.join(JOURNAL), &next)?;
            self.entries = Arc::new(next);
            intake.stage = RESERVE_BOUND;
            self.call = Some(batch(intake, remotes));
        } else {
            let mut next = self.entries.as_ref().clone();
            next.get_mut(&intake.attempt)
                .expect("journaled binding")
                .unconfirmed = false;
            record(&root.join(JOURNAL), &next)?;
            self.entries = Arc::new(next);
        }
        Ok(())
    }

    pub(crate) fn intake_in_progress(&self) -> bool {
        self.intake.is_some() || self.call.is_some()
    }

    fn acknowledged(&self, attempt: &str) -> bool {
        self.entries
            .get(attempt)
            .is_some_and(|entry| !entry.unconfirmed)
    }

    pub(crate) fn allows(&self, job: &crate::Job, host: &str) -> bool {
        let attempt = job.attempt_id();
        job.tla.is_some()
            || self.token(&attempt, host).is_some()
            || (!crate::runner_image_fence::enabled() && !self.entries.contains_key(&attempt))
    }

    pub(crate) fn release(
        &mut self,
        jobs: &crate::jobs::Jobs,
        remotes: &Runners,
        tasks: &mut crate::pool_service::Tasks,
        now: Instant,
    ) {
        if self.entries.is_empty()
            || tasks.contains_key(RELEASE_TASK)
            || self.retry_at.is_some_and(|retry| now < retry)
        {
            return;
        }
        let live: BTreeSet<_> = jobs
            .values()
            .filter(|job| job.phase != wrq_runner::Phase::Ended)
            .map(crate::Job::attempt_id)
            .collect();
        let mut candidates = self
            .entries
            .iter()
            .filter(|(attempt, _)| {
                !live.contains(*attempt)
                    && self
                        .intake
                        .as_ref()
                        .is_none_or(|i| i.attempt != attempt.as_str())
            })
            .flat_map(|(attempt, entry)| entry.epochs.keys().map(move |host| (attempt, host)))
            .filter(|(_, host)| remotes.contains_key(*host));
        let after = self.last.as_ref().map(|(attempt, host)| (attempt, host));
        let Some((attempt, host)) = candidates
            .clone()
            .find(|key| Some(*key) > after)
            .or_else(|| candidates.next())
        else {
            return;
        };
        let mut request = RunnerRequest::new(RELEASE_KNOWN, attempt);
        request.image_reservation = self
            .entries
            .get(attempt)
            .and_then(|entry| entry.epochs.get(host))
            .cloned();
        request.expected_host = Some(host.clone());
        let remote = Arc::clone(&remotes[host]);
        self.last = Some((attempt.clone(), host.clone()));
        self.retry_at = Some(now + Duration::from_secs(1));
        tasks.insert(
            RELEASE_TASK.into(),
            wrq_runner::spawn_named("image-release", move || remote.call(&request)),
        );
    }

    /// The reply belongs to the single in-flight RELEASE_KNOWN request.
    pub(crate) fn release_target(&self) -> Option<(&str, &str)> {
        self.last
            .as_ref()
            .map(|(attempt, host)| (attempt.as_str(), host.as_str()))
    }

    pub(crate) fn released(&mut self, root: &Path, reply: Result<RunnerReply>) -> Result<()> {
        let (attempt, host) = self.last.as_ref().expect("release was scheduled");
        if !reply.is_ok_and(|reply| reply.host.as_ref() == Some(host) && reply.error.is_none()) {
            return Ok(());
        }
        let mut next = self.entries.as_ref().clone();
        let entry = next.get_mut(attempt).expect("active release has a binding");
        entry.epochs.remove(host);
        if entry.epochs.is_empty() {
            next.remove(attempt);
        }
        record(&root.join(JOURNAL), &next)?;
        self.entries = Arc::new(next);
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("pool image intake requires a reservation")]
struct NeedsReservation {
    attempt: String,
    hosts: BTreeSet<String>,
}

type Commit<S> = Box<dyn FnOnce(&mut Manager<S>, u64) -> Result<crate::Response> + Send>;
type Reply = Box<dyn FnOnce(Result<crate::Response>) + Send>;

pub(crate) struct Deferred<S> {
    attempt: String,
    deadline: UnixMillis,
    commit: Result<Commit<S>>,
    reply: Reply,
    pub(crate) forgejo_handle: Option<String>,
}

impl PoolFence {
    fn deadline_error(&self, attempt: &str) -> anyhow::Error {
        let message = self.entries.get(attempt).map_or_else(
            || "pool image intake deadline reached; retry".into(),
            |entry| {
                let hosts = entry.epochs.keys().cloned().collect::<Vec<_>>().join(", ");
                format!("pool image intake deadline reached; release unconfirmed on {hosts}; reservation remains held; retry")
            },
        );
        RetryIntake(message).into()
    }

    pub(crate) fn require(
        &self,
        pool: &wrq_core::Pool,
        job: &mut wrq_core::PoolJob,
        attempt: &str,
    ) -> Result<()> {
        if !crate::runner_image_fence::enabled() {
            return Ok(());
        }
        let hosts = pool.submission_hosts(job)?;
        if self.intake.as_ref().is_some_and(|i| i.attempt == attempt)
            && hosts.iter().all(|host| self.token(attempt, host).is_some())
        {
            return Ok(());
        }
        Err(NeedsReservation {
            attempt: attempt.into(),
            hosts,
        }
        .into())
    }
}

impl<S: Store> Manager<S> {
    pub(crate) fn defer_intake(
        &mut self,
        error: &mut anyhow::Error,
        now: u64,
        callbacks: impl FnOnce() -> (Commit<S>, Reply),
    ) -> bool {
        self.defer_intake_at(error, UnixMillis::from_millis(now), callbacks)
    }

    /// Retain only one pending request. A refused request never creates a ledger row.
    pub(crate) fn defer_intake_at(
        &mut self,
        error: &mut anyhow::Error,
        now: UnixMillis,
        callbacks: impl FnOnce() -> (Commit<S>, Reply),
    ) -> bool {
        let Some(needed) = error.downcast_ref::<NeedsReservation>() else {
            return false;
        };
        let result = if self.deferred_intake.is_some() {
            Err(anyhow::anyhow!("pool image intake busy; retry"))
        } else {
            self.pool_fence
                .begin(&needed.attempt, needed.hosts.clone(), &self.runners)
        };
        if let Err(refusal) = result {
            *error = RetryIntake(refusal.to_string()).into();
            return false;
        }
        let (commit, reply) = callbacks();
        self.deferred_intake = Some(Deferred {
            attempt: needed.attempt.clone(),
            deadline: now.saturating_add(Duration::from_secs(wrq_core::INTAKE_REPLY_SECS)),
            commit: Ok(commit),
            reply,
            forgejo_handle: None,
        });
        true
    }

    pub(crate) fn withdraw_forgejo_intake(&mut self) {
        if let Some(pending) = &mut self.deferred_intake {
            self.pool_fence.finish(&pending.attempt);
            pending.commit = Err(anyhow::anyhow!("Forgejo handle is no longer waiting"));
        }
    }

    #[cfg(test)]
    pub(crate) fn advance_pool_intake(&mut self, remotes: &Runners, now: u64) -> Result<()> {
        self.advance_pool_intake_at(remotes, UnixMillis::from_millis(now))
    }

    pub(crate) fn advance_pool_intake_at(
        &mut self,
        remotes: &Runners,
        now: UnixMillis,
    ) -> Result<()> {
        let Some(mut pending) = self.deferred_intake.take() else {
            return self.pool_fence.progress(&self.root, remotes);
        };
        let attempt = &pending.attempt;
        let expired = now >= pending.deadline;
        if !expired {
            self.pool_fence.progress(&self.root, remotes)?;
        }
        let result = if expired {
            Err(self.pool_fence.deadline_error(attempt))
        } else if self.pool_fence.acknowledged(attempt) && pending.commit.is_ok() {
            (pending.commit?)(self, now.as_millis())
        } else if self.pool_fence.intake.is_none() && !self.pool_fence.entries.contains_key(attempt)
        {
            Err(pending.commit.err().unwrap_or_else(|| {
                RetryIntake("pool image reservation refused; retry".into()).into()
            }))
        } else {
            self.deferred_intake = Some(pending);
            return Ok(());
        };
        self.pool_fence.finish(attempt);
        if let Err(error) = result {
            if !expired && self.pool_fence.entries.contains_key(attempt) {
                pending.commit = Err(error);
                self.deferred_intake = Some(pending);
                return Ok(());
            }
            (pending.reply)(Err(error));
        } else {
            (pending.reply)(result);
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct RetryIntake(pub(crate) String);

fn token<'a>(
    entries: &'a BTreeMap<String, Reservation>,
    attempt: &str,
    host: &str,
) -> Option<&'a str> {
    entries
        .get(attempt)
        .filter(|entry| !entry.unconfirmed)
        .and_then(|entry| entry.epochs.get(host).map(String::as_str))
}

#[cfg(test)]
#[path = "tests/pool_image_fence_tests.rs"]
mod tests;

fn batch(intake: &Intake, remotes: &Runners) -> thread::JoinHandle<bool> {
    let Intake {
        attempt,
        binding,
        stage,
        ..
    } = intake;
    let calls: Vec<_> = binding
        .epochs
        .iter()
        .map(|(host, epoch)| {
            let mut request = RunnerRequest::new(stage, attempt);
            request.image_reservation = Some(epoch.clone());
            request.expected_host = Some(host.clone());
            (remotes[host].clone(), request)
        })
        .collect();
    wrq_runner::spawn_named("image-fence", move || {
        calls.into_iter().all(|(runner, request)| {
            runner
                .call(&request)
                .is_ok_and(|reply| reply.host == request.expected_host)
        })
    })
}
