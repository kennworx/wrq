//! Accepts concurrent local runner requests and drains service calls on stop.
//! Bounds active requests and joins the accept and attempt threads during service stop.

use super::{
    respond_with_wake, thread, Arc, ArchiveLimits, AtomicBool, AttemptLocks, Duration, PathBuf,
    Polls, Result, Runner, RwLock, UnixListener, UnixStream,
};

const MAX_CONCURRENT_REQUESTS: usize = 64;

#[derive(Clone)]
pub(super) struct AcceptContext {
    pub(super) runner: Arc<Runner>,
    pub(super) locks: Arc<AttemptLocks>,
    pub(super) maintenance: Arc<RwLock<()>>,
    pub(super) root: PathBuf,
    pub(super) limits: ArchiveLimits,
    pub(super) restart: Arc<AtomicBool>,
    pub(super) wake: std::sync::mpsc::Sender<()>,
}

pub(super) struct AcceptLoop {
    stop: tokio::sync::watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl AcceptLoop {
    pub(super) fn stop_and_join(mut self) {
        let _ = self.stop.send(true);
        if let Some(task) = self.task.take() {
            let _ = wrq_runner::block_on_io(task);
        }
    }
}

impl Drop for AcceptLoop {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

struct FinishGuard(tokio::sync::mpsc::UnboundedSender<()>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

/// Accept connections on `runner.sock` asynchronously on `io_runtime()`, driving the
/// sans-IO [`wrq_core::RunnerAcceptState`] without blocking the tick loop or async runtime threads.
pub(super) fn spawn_accept_loop(listener: UnixListener, ctx: AcceptContext) -> Result<AcceptLoop> {
    let runtime = wrq_runner::io_runtime();
    let listener = {
        let _guard = runtime.enter();
        tokio::net::UnixListener::from_std(listener)?
    };
    let (stop, stop_rx) = tokio::sync::watch::channel(false);
    let task = runtime.spawn(accept_until_stopped(listener, stop_rx, ctx));
    Ok(AcceptLoop {
        stop,
        task: Some(task),
    })
}

async fn accept_until_stopped(
    listener: tokio::net::UnixListener,
    mut stop: tokio::sync::watch::Receiver<bool>,
    ctx: AcceptContext,
) {
    let mut state = wrq_core::RunnerAcceptState::new(MAX_CONCURRENT_REQUESTS);
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut listener = Some(listener);
    while !state.is_drained() {
        tokio::select! {
            biased;
            _ = stop.changed(), if !state.stopping() => {
                if matches!(
                    state.step(wrq_core::AcceptEvent::StopRequested),
                    wrq_core::AcceptAction::CloseListener | wrq_core::AcceptAction::Drained
                ) {
                    listener = None;
                }
            }
            Some(()) = done_rx.recv(), if state.in_flight() > 0 => {
                let _ = state.step(wrq_core::AcceptEvent::RequestFinished);
            }
            accepted = accept_blocking_socket(listener.as_ref()), if state.can_accept() => {
                match accepted {
                    Ok(socket) => {
                        if state.step(wrq_core::AcceptEvent::ConnectionArrived)
                            == wrq_core::AcceptAction::Dispatch
                        {
                            dispatch_connection(&ctx, &done_tx, socket);
                        }
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        }
    }
}

async fn accept_blocking_socket(
    listener: Option<&tokio::net::UnixListener>,
) -> std::io::Result<UnixStream> {
    let (stream, _) = listener
        .ok_or_else(|| std::io::Error::other("listener closed"))?
        .accept()
        .await?;
    let socket = stream.into_std()?;
    socket.set_nonblocking(false)?;
    Ok(socket)
}

fn dispatch_connection(
    ctx: &AcceptContext,
    done_tx: &tokio::sync::mpsc::UnboundedSender<()>,
    socket: UnixStream,
) {
    let ctx = ctx.clone();
    let guard = FinishGuard(done_tx.clone());
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        respond_with_wake(
            &ctx.root,
            &ctx.runner,
            &ctx.locks,
            &ctx.maintenance,
            socket,
            ctx.limits,
            Some((&ctx.restart, &ctx.wake)),
        );
    });
}

/// Wait for the service's threads at stop; a Docker fault of the last maintenance is only logged.
pub(crate) fn join_service(
    polls: Polls,
    upkeep: Option<thread::JoinHandle<Result<bool>>>,
) -> Result<()> {
    for (_, task) in polls {
        let _finished = task.join();
    }
    if let Some(task) = upkeep {
        let result = task
            .join()
            .map_err(|_panic| anyhow::anyhow!("runner maintenance panicked"))?;
        if let Err(error) = result {
            if !crate::docker_retry::is_docker(&error) {
                return Err(error);
            }
            eprintln!("wrq: runner maintenance during stop: {error:#}");
        }
    }
    Ok(())
}
