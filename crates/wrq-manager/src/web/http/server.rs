//! Owns the LAN listener and drains HTTP operations on the manager loop.
//! Reads and mutations return through their original reply channels.
#[cfg(test)]
use super::{
    job_page::{add_resource_figures, add_usage_profile, snapshot_jobs, snapshot_record},
    job_routes::{add_build_log_presence, log_file, scan_view_log, view},
    response::HttpError,
};
use super::{
    list_snapshots::ListSnapshots,
    transport::{handle_http, serve_http, HttpApp},
    Answer, ContextData, HttpServer, Operation, OperationReply, Snapshot,
};
use crate::{Manager, Request, Response as Reply, State, Store};
use anyhow::Result;
use axum::Router;
#[cfg(test)]
use std::{collections::BTreeMap, sync::atomic::AtomicUsize};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, Semaphore};

impl HttpServer {
    pub(crate) fn attach_live_runner(&self, runner: &Arc<wrq_runner::Runner>) {
        drop(self.context.live_runner.set(Arc::clone(runner)));
    }

    pub(crate) fn sync_pool_remotes(&self, remotes: &crate::runner_transport::Runners) {
        if let Ok(mut guard) = self.context.pool_remotes.lock() {
            *guard = remotes.clone();
        }
    }

    pub(crate) fn poll_fleet_restart<S: Store>(
        &mut self,
        c: &mut Manager<S>,
        remotes: Option<&crate::runner_transport::Runners>,
        shutdown: &AtomicBool,
    ) {
        let mut changed = false;
        while let Ok((action, reply)) = self.fleet_actions.try_recv() {
            let result = crate::fleet_restart::handle_action(
                c,
                &self.context.pending_restart,
                action,
                crate::service::now(),
            );
            changed |= result.is_ok();
            let _sent = reply.send(result);
        }
        let step_changed =
            crate::fleet_restart::step_restart(c, &self.context.pending_restart, remotes, shutdown);
        if changed || step_changed {
            self.publish_list_snapshot(c);
        }
    }

    pub(crate) fn poll_update<S: Store>(
        &mut self,
        c: &mut Manager<S>,
        runner: &wrq_runner::Runner,
    ) {
        if let Ok((prepared, reply, sending)) = self.update_switches.try_recv() {
            let scheduled = prepared.schedule(c, runner);
            if scheduled.is_ok() {
                self.update_reply = sending;
            }
            let _sent = reply.send(scheduled);
        }
    }

    pub(crate) fn update_reply_pending(&self) -> bool {
        self.update_reply.strong_count() > 0
    }

    pub(crate) fn update_checks(&self) -> Arc<crate::update::Checks> {
        Arc::clone(&self.context.update_checks)
    }
    #[cfg(any(test, feature = "fixtures"))]
    pub(crate) fn bind(address: &str, root: &Path, host: &str) -> Result<Self> {
        Self::bind_shared(address, root, host, ListSnapshots::shared(host))
    }

    #[cfg(any(test, feature = "fixtures"))]
    pub(crate) fn bind_shared(
        address: &str,
        root: &Path,
        host: &str,
        list_snapshots: Arc<Mutex<ListSnapshots>>,
    ) -> Result<Self> {
        Self::bind_with_source(
            address,
            root,
            host,
            list_snapshots,
            Arc::new(crate::http_attempt_log::NoHistory),
        )
    }

    pub(crate) fn bind_with_source(
        address: &str,
        root: &Path,
        host: &str,
        list_snapshots: Arc<Mutex<ListSnapshots>>,
        historical: Arc<dyn crate::http_attempt_log::HistoricalLogSource>,
    ) -> Result<Self> {
        Self::from_listener(
            std::net::TcpListener::bind(address)?,
            root,
            host,
            list_snapshots,
            historical,
        )
    }

    #[expect(
        clippy::too_many_lines,
        reason = "listener startup keeps its existing lifecycle together"
    )]
    pub(crate) fn from_listener(
        listener: std::net::TcpListener,
        root: &Path,
        host: &str,
        list_snapshots: Arc<Mutex<ListSnapshots>>,
        historical: Arc<dyn crate::http_attempt_log::HistoricalLogSource>,
    ) -> Result<Self> {
        #[cfg(any(test, feature = "fixtures"))]
        let local_addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let runtime = wrq_runner::io_runtime();
        let tcp = {
            let _entered = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let (context, inbox) = ContextData::new(
            root,
            host,
            &list_snapshots,
            historical,
            crate::sample_store::open_beside(root),
        )?;
        let adapter = Arc::new(crate::http_adapter::Adapter::new(Arc::clone(&context))?);
        let app = Arc::new(HttpApp {
            context: Arc::clone(&context),
            adapter,
            active_slots: Arc::new(Semaphore::new(32)),
        });
        let router = Router::new().fallback(handle_http).with_state(app);
        let (receiver_start, ready) = oneshot::channel();
        let (receiver_stop, stopped) = oneshot::channel();
        let (done_send, receiver_done) = mpsc::channel();
        let (error_send, receiver_errors) = mpsc::channel();
        #[cfg(all(test, target_os = "linux"))]
        let blocking_runtime = runtime.clone();
        runtime.spawn(async move {
            serve_http(tcp, router, ready, stopped, error_send).await;
            let _sent = done_send.send(());
        });
        Ok(Self {
            snapshot: Snapshot::default(),
            lease_revision: 0,
            list_snapshots,
            #[cfg(any(test, feature = "fixtures"))]
            local_addr,
            receiver_stop: Some(receiver_stop),
            receiver_start: Some(receiver_start),
            receiver_done: Some(receiver_done),
            receiver_errors,
            context,
            operations: inbox.operations,
            pending_operation: None,
            update_switches: inbox.update_switches,
            fleet_actions: inbox.fleet_actions,
            update_reply: std::sync::Weak::new(),
            wake: Some(inbox.wake),
            request_costs: Vec::new(),
            replay_listener: None,
            #[cfg(all(test, target_os = "linux"))]
            blocking_runtime,
        })
    }

    pub(crate) fn with_replay(mut self, listener: Option<std::net::TcpListener>) -> Result<Self> {
        listener
            .map(|listener| {
                crate::replay_listener::Listener::new(listener, Arc::clone(&self.context))
            })
            .transpose()
            .map(|replay| {
                self.replay_listener = replay;
                self
            })
    }

    pub(crate) fn with_auth(self, config: Option<wrq_core::AuthConfig>) -> Result<Self> {
        self.set_auth(config)?;
        Ok(self)
    }

    pub(crate) fn set_auth(&self, config: Option<wrq_core::AuthConfig>) -> Result<()> {
        let state = crate::auth::AuthState::from_config(config)?.map(Arc::new);
        self.context.auth.store(state);
        Ok(())
    }

    #[cfg(any(test, feature = "fixtures"))]
    pub(crate) fn address(&self) -> String {
        self.local_addr.to_string()
    }

    #[cfg(test)]
    pub(crate) fn client_list_context(&self) -> Arc<ContextData> {
        Arc::clone(&self.context)
    }

    #[cfg(test)]
    pub(crate) fn drop_test_operation(&self) {
        drop(
            self.operations
                .recv_timeout(Duration::from_secs(2))
                .unwrap(),
        );
    }

    #[cfg(test)]
    pub(crate) fn close_test_operations(&mut self) {
        let (_send, receive) = mpsc::channel();
        self.operations = receive;
    }

    #[cfg(test)]
    pub(crate) fn execute_then_drop_test_operation<S: Store>(&self, coordinator: &mut Manager<S>) {
        let operation = self
            .operations
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        coordinator
            .handle(operation.command.as_ref().unwrap(), crate::service::now())
            .unwrap();
    }

    #[cfg(test)]
    pub(crate) fn enqueue_test_operations(&self, count: usize) -> Vec<Receiver<Result<Answer>>> {
        (0..count)
            .map(|_| self.enqueue_test_operation(None))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn enqueue_test_operation(
        &self,
        command: Option<Request>,
    ) -> Receiver<Result<Answer>> {
        let (reply, receive) = mpsc::sync_channel(1);
        self.context
            .send
            .send(Operation {
                origin: None,
                command,
                snapshot: false,
                history: false,
                job_id: None,
                reply: OperationReply::Sync(reply),
            })
            .unwrap();
        self.context.wake.send(()).unwrap();
        receive
    }

    #[cfg(test)]
    pub(crate) fn ask_count(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.context.ask_count)
    }

    #[cfg(test)]
    pub(crate) fn status_count(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.context.status_count)
    }

    #[cfg(test)]
    pub(crate) fn set_handler_barrier(&self, barrier: Arc<std::sync::Barrier>) {
        *self.context.handler_barrier.lock().unwrap() = Some(barrier);
    }

    #[cfg(test)]
    pub(crate) fn poll_clock(&self) -> crate::http_replay::PollClockControl {
        Arc::clone(&self.context.poll_clock.control)
    }

    #[cfg(test)]
    pub(crate) fn handler_ids(
        &self,
    ) -> Arc<Mutex<std::collections::HashSet<std::thread::ThreadId>>> {
        Arc::clone(&self.context.handler_ids)
    }

    #[cfg(test)]
    pub(crate) fn old_jobs_view(
        &self,
        state: &State,
        query: &BTreeMap<String, String>,
    ) -> Result<serde_json::Value> {
        let records = state
            .jobs
            .values()
            .map(|job| view(state, job, &self.context, false))
            .collect::<Result<Vec<_>>>()?;
        Ok(crate::http_views::filter_records(records, query))
    }

    #[cfg(test)]
    pub(crate) fn parity_jobs_at(
        &self,
        state: &State,
        snapshot: &crate::jobs::ListSnapshot,
        now: u64,
    ) -> Result<(serde_json::Value, serde_json::Value)> {
        let records = state
            .jobs
            .values()
            .map(|job| {
                let mut value =
                    crate::http_views::job_at(state, job, &self.context.host, false, now)?;
                let counted = job
                    .attempt
                    .as_ref()
                    .and_then(|attempt| attempt.log_lines)
                    .filter(|_| job.phase == wrq_runner::Phase::Ended);
                if let Some(lines) = counted {
                    value["lines"] = serde_json::json!(lines);
                } else {
                    scan_view_log(&mut value, log_file(&self.context, job));
                }
                Ok(value)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((
            serde_json::json!(records),
            snapshot_jobs(&self.context, snapshot, &BTreeMap::new(), now)?,
        ))
    }

    #[cfg(test)]
    pub(crate) fn parity_detail_at(
        &self,
        state: &State,
        snapshot: &crate::jobs::ListSnapshot,
        id: &str,
        now: u64,
    ) -> Result<(serde_json::Value, serde_json::Value)> {
        let job = &state.jobs[id];
        let mut old = crate::http_views::job_at(state, job, &self.context.host, true, now)?;
        add_build_log_presence(&self.context, id, &mut old);
        add_resource_figures(
            &self.context,
            &mut old,
            &crate::http_figures::Input::new(job),
            now,
        );
        add_usage_profile(
            self.context.figures_store.as_ref(),
            &mut old,
            job,
            state.jobs.values(),
            &state.ledger.config().admit_by_history,
            now,
        );
        scan_view_log(&mut old, log_file(&self.context, job));
        let compact = snapshot.jobs[id]
            .as_ref()
            .as_ref()
            .map_err(|error| anyhow::anyhow!(error.clone()))?;
        Ok((
            old,
            snapshot_record(
                &self.context,
                snapshot,
                compact,
                wrq_core::UnixMillis::from_millis(now),
                true,
            )?,
        ))
    }

    #[cfg(test)]
    pub(crate) fn snapshot_queue_at(&self, now: u64) -> Result<Reply> {
        self.context
            .queue_at(wrq_core::UnixMillis::from_millis(now))
    }

    #[cfg(test)]
    pub(crate) fn unpublished_queue_and_capabilities_status(&self) -> (bool, bool) {
        (
            self.context.queue().is_err(),
            self.context.capabilities().is_err(),
        )
    }

    #[cfg(test)]
    pub(crate) fn unpublished_hosts_status(&self) -> u16 {
        let error = self.context.hosts().unwrap_err();
        error
            .downcast_ref::<HttpError>()
            .map_or(500, |error| error.status)
    }

    #[cfg(test)]
    pub(crate) fn has_snapshot(&self) -> bool {
        self.snapshot.state.is_some()
    }

    pub(crate) fn publish_list_snapshot<S: Store>(&mut self, coordinator: &mut Manager<S>) {
        publish_list_snapshot(&self.list_snapshots, coordinator);
    }

    pub(crate) fn take_request_costs(&mut self) -> Vec<String> {
        std::mem::take(&mut self.request_costs)
    }

    pub(crate) fn wake_sender(&self) -> mpsc::Sender<()> {
        self.context.wake.clone()
    }

    pub(crate) fn take_wake(&mut self) -> Receiver<()> {
        self.wake.take().expect("wake receiver already taken")
    }

    pub(crate) fn poll<S: Store>(&mut self, coordinator: &mut Manager<S>) -> Result<()> {
        self.request_costs.clear();
        let wake = self.wake.as_ref().expect("pool retains its wake receiver");
        while wake.try_recv().is_ok() {}
        self.poll_limit(coordinator, usize::MAX)
    }

    pub(crate) fn poll_pool_idle<S: Store>(
        &mut self,
        coordinator: &mut Manager<S>,
        duration: Duration,
    ) -> Result<()> {
        let deadline = Instant::now() + duration;
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            let wake = self.wake.as_ref().expect("pool retains its wake receiver");
            if wake.recv_timeout(remaining).is_err() {
                break;
            }
            if crate::service::coalesce_wakes(wake, &self.context.wake, deadline) {
                self.poll_bounded(coordinator)?;
            }
        }
        Ok(())
    }

    pub(crate) fn poll_bounded<S: Store>(&mut self, coordinator: &mut Manager<S>) -> Result<()> {
        self.poll_limit(coordinator, 64)
    }

    fn defer_submit<S: Store>(
        &self,
        coordinator: &mut Manager<S>,
        command: Option<&Request>,
        reply: &SyncSender<Result<Answer>>,
        error: &mut anyhow::Error,
        now: wrq_core::UnixMillis,
    ) -> bool {
        coordinator.defer_intake(error, now.as_millis(), || {
            let request = command.expect("deferred submission").clone();
            let reply = reply.clone();
            let snapshots = Arc::clone(&self.list_snapshots);
            (
                Box::new(move |coordinator, now| {
                    let mut response = coordinator.handle(&request, now)?;
                    response.recovering = coordinator.recovering;
                    publish_list_snapshot(&snapshots, coordinator);
                    Ok(response)
                }),
                Box::new(move |result| {
                    let _sent = reply.send(result.map(|response| Answer {
                        state: None,
                        job: None,
                        response,
                    }));
                }),
            )
        })
    }

    fn poll_limit<S: Store>(&mut self, coordinator: &mut Manager<S>, limit: usize) -> Result<()> {
        self.context.recovering.store(
            coordinator.recovering.map_or(0, |jobs| jobs + 1),
            Ordering::Relaxed,
        );
        if self.context.host_snapshot.load().is_none() {
            self.publish_list_snapshot(coordinator);
        }
        if let Some(start) = self.receiver_start.take() {
            let _sent = start.send(());
        }
        if let Some(replay) = &mut self.replay_listener {
            replay.start();
        }
        for _ in 0..limit {
            let Some(operation) = self
                .pending_operation
                .take()
                .or_else(|| self.operations.try_recv().ok())
            else {
                break;
            };
            // Skip cancelled wait reads; they never mutate state.
            if matches!(&operation.reply, OperationReply::Wait(reply, _) if reply.is_closed()) {
                continue;
            }
            let revision = coordinator.revision;
            let lease_revision = coordinator.lease_revision;
            let started = Instant::now();
            let origin = operation
                .origin
                .clone()
                .unwrap_or_else(|| "http path=unknown".into());
            let now = crate::service::now_unix();
            let mut result = operation.command.as_ref().map_or_else(
                || Ok(Reply::default()),
                |request| {
                    let mut response = coordinator.handle_at(request, now)?;
                    response.recovering = coordinator.recovering;
                    response.recovery_checked = coordinator.recovery_checked;
                    Ok(response)
                },
            );
            if let (Err(error), OperationReply::Sync(reply)) = (&mut result, &operation.reply) {
                if self.defer_submit(coordinator, operation.command.as_ref(), reply, error, now) {
                    continue;
                }
            }
            let answer = result.and_then(|response| {
                let state = if operation.snapshot {
                    if self.lease_revision != coordinator.lease_revision {
                        self.snapshot.state = None;
                        self.lease_revision = coordinator.lease_revision;
                    }
                    let now = wrq_runner::clock::std_instant();
                    let mut state = self.snapshot.get(now, coordinator.revision, || {
                        Ok(coordinator.snapshot_with_leases())
                    })?;
                    if operation.history {
                        Arc::make_mut(&mut state).history = Some(coordinator.history_disk()?);
                    }
                    Some(state)
                } else {
                    None
                };
                Self::read_answer(coordinator, &operation, state, response)
            });
            if coordinator.revision != revision || coordinator.lease_revision != lease_revision {
                self.publish_list_snapshot(coordinator);
            }
            match operation.reply {
                OperationReply::Sync(reply) => {
                    let _sent = reply.send(answer);
                }
                OperationReply::Replay(reply, _slot) | OperationReply::Lease(reply, _slot) => {
                    let _sent = reply.send(answer);
                }
                OperationReply::Wait(reply, _slot) | OperationReply::Cancel(reply, _slot) => {
                    let _sent = reply.send(answer);
                }
            }
            self.request_costs.push(format!(
                "{origin} elapsed_ms={}",
                started.elapsed().as_millis()
            ));
        }
        if let Ok(operation) = self.operations.try_recv() {
            self.pending_operation = Some(operation);
            let _sent = self.context.wake.send(());
        }
        if let Ok(error) = self.receiver_errors.try_recv() {
            anyhow::bail!(error);
        }
        Ok(())
    }

    fn read_answer<S: Store>(
        coordinator: &Manager<S>,
        operation: &Operation,
        state: Option<Arc<State>>,
        response: Reply,
    ) -> Result<Answer> {
        Ok(Answer {
            state,
            job: operation
                .job_id
                .as_deref()
                .map(|id| coordinator.job_by_id(id))
                .transpose()?
                .flatten(),
            response,
        })
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.replay_listener.take();
        self.context.stop.store(true, Ordering::Relaxed);
        self.receiver_start.take();
        self.receiver_stop.take();
        if let Some(done) = self.receiver_done.take() {
            let _finished = done.recv();
        }
    }
}

#[cfg(test)]
pub(crate) fn get_status_in_process(
    coordinator: &mut Manager<crate::SqliteStore>,
) -> serde_json::Value {
    let snapshots = ListSnapshots::shared("fixture");
    publish_list_snapshot(&snapshots, coordinator);
    let (context, inbox) = ContextData::new(
        &coordinator.root,
        "fixture",
        &snapshots,
        Arc::new(crate::http_attempt_log::NoHistory),
        None,
    )
    .unwrap();
    let adapter = crate::http_adapter::Adapter::new(context).unwrap();
    let (status, body) = std::thread::scope(|scope| {
        // Drive the status operation when it arrives, without a listener or polling loop.
        let operations = inbox.operations;
        let answer = scope.spawn(move || {
            let operation = operations.recv_timeout(Duration::from_secs(2)).unwrap();
            let request = operation.command.unwrap();
            assert_eq!(request.verb, "status");
            assert!(request.http_status);
            let OperationReply::Sync(reply) = operation.reply else {
                panic!("expected a status reply channel");
            };
            let response = coordinator.handle(&request, 1_000).map(|response| Answer {
                state: None,
                job: None,
                response,
            });
            reply.send(response).unwrap();
        });
        let response = adapter.get_in_process("/api/v1/client/status").unwrap();
        answer.join().unwrap();
        response
    });
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    serde_json::from_slice(&body).unwrap()
}

pub(crate) fn list_snapshots(http: Option<&HttpServer>, host: &str) -> Arc<Mutex<ListSnapshots>> {
    http.map_or_else(
        || ListSnapshots::shared(host),
        |http| Arc::clone(&http.list_snapshots),
    )
}

pub(crate) fn publish_list_snapshot_if_due<S: Store>(
    snapshots: &Arc<Mutex<ListSnapshots>>,
    coordinator: &mut Manager<S>,
) {
    let started = std::time::Instant::now();
    let published = snapshots
        .lock()
        .expect("list snapshot lock poisoned")
        .publish_if_due(coordinator);
    if published {
        wrq_runner::log_sample_copy(format_args!(
            "stage=snapshot end elapsed_ms={}",
            started.elapsed().as_millis()
        ));
    }
}

pub(crate) fn publish_list_snapshot<S: Store>(
    snapshots: &Arc<Mutex<ListSnapshots>>,
    coordinator: &mut Manager<S>,
) {
    let started = std::time::Instant::now();
    wrq_runner::log_sample_copy(format_args!(
        "stage=snapshot start ms={}",
        crate::service::now()
    ));
    snapshots
        .lock()
        .expect("list snapshot lock poisoned")
        .publish(coordinator);
    wrq_runner::log_sample_copy(format_args!(
        "stage=snapshot end elapsed_ms={}",
        started.elapsed().as_millis()
    ));
}
