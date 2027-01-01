//! Issues queue requests and reads published snapshots.
//! Direct client operations keep their existing admission and reply channels.
use super::{
    job_routes::hosts_view,
    request_origin,
    response::{dropped_request, fault, request_not_accepted},
    Answer, ContextData, Operation, OperationReply,
};
use crate::{Request, Response as Reply, State};
use anyhow::{Context, Result};
use std::sync::{atomic::Ordering, mpsc, Arc};
use std::time::Duration;
use wrq_core::UnixMillis;

#[derive(Debug, thiserror::Error)]
#[error("coordinator status read exceeded its snapshot wait")]
struct StatusTickTimeout;

impl ContextData {
    pub(crate) fn live_status(&self, request: Request) -> Result<Reply> {
        let mut response = match self.ask(Some(request.clone()), false) {
            Ok(answer) => {
                let mut response = answer.response;
                self.attach_client_waiting(&mut response)?;
                response
            }
            Err(error) if error.is::<StatusTickTimeout>() => {
                let snapshot = self
                    .host_snapshot
                    .load_full()
                    .context("job snapshot unavailable")?;
                crate::manager::snapshot_status(&snapshot, &request, &self.host)?
            }
            Err(error) => return Err(error),
        };
        if let Some(runner) = self.live_runner.get() {
            for job in &mut response.jobs {
                crate::live_readings::status(runner, job);
            }
        }
        Ok(response)
    }

    pub(crate) fn ask(&self, command: Option<Request>, snapshot: bool) -> Result<Answer> {
        self.ask_inner(command, snapshot, false, None)
    }

    fn ask_inner(
        &self,
        command: Option<Request>,
        snapshot: bool,
        history: bool,
        job_id: Option<&str>,
    ) -> Result<Answer> {
        #[cfg(test)]
        {
            self.ask_count.fetch_add(1, Ordering::Relaxed);
            if command
                .as_ref()
                .is_some_and(|request| request.verb == "status")
            {
                self.status_count.fetch_add(1, Ordering::Relaxed);
            }
        }
        let operation = command
            .as_ref()
            .map_or("snapshot", |request| request.verb.as_str())
            .to_owned();
        let retryable = command.is_none();
        let bounded_status = self.live_runner.get().is_some()
            && command.as_ref().is_some_and(|request| request.http_status)
            && self.host_snapshot.load().is_some();
        let (reply, receive) = mpsc::sync_channel(1);
        self.send
            .send(Operation {
                origin: request_origin(),
                command,
                snapshot,
                history,
                job_id: job_id.map(str::to_owned),
                reply: OperationReply::Sync(reply),
            })
            .map_err(|_error| request_not_accepted(&operation))?;
        let _sent = self.wake.send(());
        if bounded_status {
            return match receive.recv_timeout(Duration::from_millis(250)) {
                Ok(reply) => reply,
                Err(mpsc::RecvTimeoutError::Timeout) => Err(StatusTickTimeout.into()),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    Err(dropped_request(&operation, retryable))
                }
            };
        }
        // A mutation may have committed before its reply sender was dropped.
        receive
            .recv()
            .map_err(|_error| dropped_request(&operation, retryable))?
    }

    pub(crate) async fn cancel_at(
        &self,
        request: Request,
        direct: crate::replay_listener::DirectCancel,
    ) -> Result<Answer> {
        let (reply, receive) = tokio::sync::oneshot::channel();
        let path = wrq_api::api::wrq::Operation::CLIENT_CANCEL.as_ref().path;
        self.send
            .send(Operation {
                origin: Some(format!("http path={path:?} client={}", direct.peer)),
                command: Some(request),
                snapshot: false,
                history: false,
                job_id: None,
                // Once enqueued, the tick owns the mutation and retains admission
                // even if the HTTP listener drops its reply receiver.
                reply: OperationReply::Cancel(reply, direct.slot),
            })
            .map_err(|_closed| request_not_accepted("cancel"))?;
        let _sent = self.wake.send(());
        receive
            .await
            .map_err(|_closed| dropped_request("cancel", false))?
    }

    pub(crate) async fn renew_lease_at(
        &self,
        request: Request,
        peer: std::net::SocketAddr,
    ) -> Result<()> {
        const OP: &str = "wait"; // The existing exec operation that renews the lease.
        let slot = Arc::clone(&self.lease_slots)
            .try_acquire_owned()
            .map_err(|_full| request_not_accepted(OP))?;
        let (reply, receive) = tokio::sync::oneshot::channel();
        let path = wrq_api::api::wrq::Operation::CLIENT_LEASE.as_ref().path;
        self.send
            .send(Operation {
                origin: Some(format!("http path={path} peer={peer}")),
                command: Some(request),
                snapshot: false,
                history: false,
                job_id: None,
                // Once accepted, the tick owns both the renewal and its permit,
                // even if the connection drops before it can receive the reply.
                reply: OperationReply::Lease(reply, slot),
            })
            .map_err(|_closed| request_not_accepted(OP))?;
        let _sent = self.wake.send(());
        receive
            .await
            .map_err(|_closed| dropped_request(OP, false))??;
        Ok(())
    }

    pub(crate) fn version(&self, all: bool) -> Result<Reply> {
        let mut reply = Reply {
            version: wrq_core::PROTOCOL_VERSION,
            recovering: self.recovering.load(Ordering::Relaxed).checked_sub(1),
            ..Reply::default()
        };
        crate::reload::answer_version(&self.root, all, &mut reply, self.idle.latest())?;
        if let Some(snapshot) = self.host_snapshot.load_full() {
            reply.image_reports =
                crate::model::image_reports(&snapshot.ledger, snapshot.pool.as_ref(), &self.host);
        }
        Ok(reply)
    }

    pub(crate) fn capabilities(&self) -> Result<Reply> {
        let snapshot = self
            .host_snapshot
            .load_full()
            .ok_or_else(|| fault(503, "host snapshot not yet available"))?;
        Ok(Reply {
            version: wrq_core::PROTOCOL_VERSION,
            tla_policy: Some(snapshot.ledger.config().tla.clone()),
            recovering: self.recovering.load(Ordering::Relaxed).checked_sub(1),
            ..Reply::default()
        })
    }

    pub(crate) fn queue(&self) -> Result<Reply> {
        self.queue_at(crate::service::now_unix())
    }

    pub(super) fn queue_at(&self, now: UnixMillis) -> Result<Reply> {
        let snapshot = self
            .host_snapshot
            .load_full()
            .ok_or_else(|| fault(503, "queue snapshot not yet available"))?;
        let queue_hold = snapshot
            .pool
            .as_ref()
            .map_or_else(|| snapshot.ledger.queue_hold(), wrq_core::Pool::queue_hold)
            .cloned();
        let drain = snapshot
            .drain
            .as_ref()
            .map_err(|error| anyhow::anyhow!(error.clone()))?
            .at(now);
        Ok(Reply {
            version: wrq_core::PROTOCOL_VERSION,
            progress: crate::deploy_hold::note(
                queue_hold.as_ref(),
                snapshot.ledger.deploy_hold_limit_minutes,
                now.as_millis(),
            ),
            queue_hold,
            drain: Some(drain),
            head_waiting: snapshot.head_waiting.clone(),
            head_memory_split: snapshot.head_memory_split,
            elastic_targets: snapshot.elastic_targets.clone(),
            recovering: self.recovering.load(Ordering::Relaxed).checked_sub(1),
            ..Reply::default()
        })
    }

    pub(super) fn hosts(&self) -> Result<(serde_json::Value, String)> {
        let snapshot = self
            .host_snapshot
            .load_full()
            .ok_or_else(|| fault(503, "host snapshot not yet available"))?;
        // A failed drain snapshot cannot supply reliable holder timing; retain the host view
        // and leave first-end timing unknown rather than guessing.
        let timings = snapshot.drain.as_ref().ok().map(|drain| {
            drain.estimate_timings(crate::service::now_unix(), &snapshot.duration_history)
        });
        let holders: Vec<_> = timings
            .iter()
            .flatten()
            .filter_map(|timing| {
                Some(wrq_core::HolderInfo {
                    id: timing.id.clone(),
                    cap_secs: timing.cap_secs?,
                    elapsed_secs: timing.elapsed_secs,
                })
            })
            .collect();
        let body = hosts_view(
            &self.host,
            &crate::model::HostViewInput {
                pool: snapshot.pool.as_ref(),
                ledger: &snapshot.ledger,
                service_waits: &snapshot.service_waits,
                holders: &holders,
                estimate_timings: Some(timings.as_deref().unwrap_or(&[])),
            },
        );
        Ok((body, snapshot.publication_stamp()))
    }

    pub(crate) fn state(&self, command: Option<Request>, history: bool) -> Result<Arc<State>> {
        self.ask_inner(command, true, history, None)?
            .state
            .context("the coordinator sent no snapshot")
    }

    pub(crate) fn job(&self, id: &str) -> Result<Arc<crate::Job>> {
        self.ask_inner(None, false, false, Some(id))?
            .job
            .ok_or_else(|| crate::http_replay::NoSuchJob.into())
    }

    pub(crate) async fn wait_direct(
        &self,
        id: &str,
        direct: &crate::replay_listener::DirectWait,
    ) -> Result<wrq_api::types::ClientWaitResult> {
        let until = tokio::time::Instant::now() + crate::http_replay::WAIT_POLL_BOUND;
        // Subscribe before the first observation so a concurrent change is not lost.
        let mut changes = self.wait_changes.subscribe();
        let mut last = None;
        let observe = async {
            loop {
                let job = self.wait_job_at(id, direct).await?;
                if job.outcome.is_some()
                    || last
                        .as_ref()
                        .is_some_and(|old: &Arc<crate::Job>| old.phase != job.phase)
                {
                    return Ok::<_, anyhow::Error>(job);
                }
                last = Some(job);
                #[cfg(test)]
                self.poll_clock.wait_parked.fetch_add(1, Ordering::Release);
                changes.changed().await?;
            }
        };
        let job = match tokio::time::timeout_at(until, observe).await {
            Ok(result) => result?,
            Err(_) => last.ok_or_else(|| {
                fault(
                    503,
                    "the coordinator did not answer the wait read in time; retry",
                )
            })?,
        };
        drop(changes);
        // The saved submission may need parsing. Keep it off the executor.
        direct
            .project(move || crate::http_replay::wait_result(&job))
            .await?
    }

    async fn wait_job_at(
        &self,
        id: &str,
        direct: &crate::replay_listener::DirectWait,
    ) -> Result<Arc<crate::Job>> {
        const OP: &str = "snapshot";
        let (reply, receive) = tokio::sync::oneshot::channel();
        let path = wrq_api::api::wrq::Operation::CLIENT_WAIT.as_ref().path;
        self.send
            .send(Operation {
                origin: Some(format!("http path={path} peer={}", direct.peer)),
                command: None,
                snapshot: false,
                history: false,
                job_id: Some(id.to_owned()),
                // The queued read keeps its share of the bound even if the peer drops.
                reply: OperationReply::Wait(reply, Arc::clone(&direct.slot)),
            })
            .map_err(|_closed| request_not_accepted(OP))?;
        let _sent = self.wake.send(());
        receive
            .await
            .map_err(|_closed| dropped_request(OP, true))??
            .job
            .ok_or_else(|| crate::http_replay::NoSuchJob.into())
    }

    pub(crate) fn job_with_state(&self, id: &str) -> Result<(Arc<crate::Job>, Arc<State>)> {
        Self::replay_job(self.ask_inner(None, true, false, Some(id))?)
    }

    pub(crate) async fn replay_job_at(
        &self,
        id: String,
        peer: std::net::SocketAddr,
    ) -> Result<(Arc<crate::Job>, Arc<State>)> {
        const OP: &str = "snapshot";
        let slot = Arc::clone(&self.replay_tick)
            .try_acquire_owned()
            .map_err(|_full| request_not_accepted(OP))?;
        let (reply, receive) = tokio::sync::oneshot::channel();
        self.send
            .send(Operation {
                origin: Some(format!(
                    "http path={} peer={peer}",
                    crate::replay_http::PATH
                )),
                command: None,
                snapshot: true,
                history: false,
                job_id: Some(id),
                reply: OperationReply::Replay(reply, slot),
            })
            .map_err(|_closed| request_not_accepted(OP))?;
        let _sent = self.wake.send(());
        Self::replay_job(
            receive
                .await
                .map_err(|_closed| dropped_request(OP, true))??,
        )
    }

    fn replay_job(answer: Answer) -> Result<(Arc<crate::Job>, Arc<State>)> {
        Ok((
            answer.job.ok_or(crate::http_replay::NoSuchJob)?,
            answer.state.context("the coordinator sent no snapshot")?,
        ))
    }
}
