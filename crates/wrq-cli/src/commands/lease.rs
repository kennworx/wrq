//! Foreground lease renewal over HTTP.
use anyhow::Result;
use std::time::Duration;

#[cfg(test)]
pub(crate) fn renew_once(
    base: &str,
    id: &str,
    worktree: &str,
    lease: &str,
    timeout: Duration,
) -> Result<()> {
    renew_with_transport(
        &crate::http_transport::UreqTransport::new(timeout),
        base,
        id,
        worktree,
        lease,
    )
}

fn renew_with_transport(
    transport: &crate::http_transport::UreqTransport,
    base: &str,
    id: &str,
    worktree: &str,
    lease: &str,
) -> Result<()> {
    use wrq_api::client::{self, wrq::client_lease};
    let request = client_lease::Request {
        id: Some(id.into()),
        worktree: Some(worktree.into()),
        x_wrq_lease: Some(lease.into()),
    };
    match pollster::block_on(client_lease::send(transport, base, &request)) {
        Ok(reply) if reply.renewed => Ok(()),
        Ok(_) => anyhow::bail!("foreground lease was not renewed"),
        Err(client::Error::Transport(error)) => {
            Err(crate::transport::HttpFault(format!("HTTP lease renewal failed: {error}")).into())
        }
        Err(client::Error::Unlisted { status, .. }) if matches!(status.as_u16(), 502..=504) => {
            Err(crate::transport::HttpFault(format!("HTTP lease renewal failed: {status}")).into())
        }
        Err(client::Error::Unlisted { status, body }) => {
            if let Ok(response) = serde_json::from_slice::<wrq_coordinator::Response>(&body) {
                if let Some(message) = response.error {
                    return Err(crate::transport::RemoteFault {
                        code: response.code,
                        message,
                    }
                    .into());
                }
            }
            // The proxy can return a bare 404 while the coordinator is restarting.
            if status.as_u16() == 404 {
                return Err(crate::transport::HttpFault(format!(
                    "HTTP lease renewal failed: {status}"
                ))
                .into());
            }
            Err(crate::transport::RemoteFault {
                code: if status.is_server_error() { 70 } else { 64 },
                message: format!("HTTP lease renewal failed: {status}"),
            }
            .into())
        }
        Err(client::Error::Decode {
            status, message, ..
        }) => Err(crate::transport::decode_fault(
            "HTTP lease renewal response",
            status,
            &message,
        )),
        Err(error) => anyhow::bail!("HTTP lease renewal failed: {error}"),
    }
}

pub(crate) struct LeaseGuard {
    stop: std::sync::mpsc::Sender<()>,
    result: std::sync::mpsc::Receiver<anyhow::Error>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LeaseGuard {
    #[cfg(test)]
    pub(crate) fn start(
        base: String,
        id: String,
        worktree: String,
        lease: String,
        interval: Duration,
        timeout: Duration,
        reconnect: Duration,
    ) -> Self {
        Self::start_with_transport(
            base,
            id,
            worktree,
            lease,
            interval,
            crate::http_transport::UreqTransport::new(timeout),
            reconnect,
        )
    }

    pub(crate) fn start_with_transport(
        base: String,
        id: String,
        worktree: String,
        lease: String,
        interval: Duration,
        transport: crate::http_transport::UreqTransport,
        reconnect: Duration,
    ) -> Self {
        let (stop, stopped) = std::sync::mpsc::channel();
        let (send, result) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut lost = None;
            let mut failures = 0_u64;
            loop {
                match renew_with_transport(&transport, &base, &id, &worktree, &lease) {
                    Ok(()) => {
                        lost = None;
                        failures = 0;
                    }
                    Err(error) if error.is::<crate::transport::HttpFault>() => {
                        let start = *lost.get_or_insert_with(std::time::Instant::now);
                        failures = failures.saturating_add(1);
                        if start.elapsed() >= reconnect {
                            drop(
                                send.send(
                                    crate::transport::ConnectionFault(crate::transport::exhausted(
                                        &error.to_string(),
                                        reconnect.as_secs(),
                                        failures,
                                    ))
                                    .into(),
                                ),
                            );
                            break;
                        }
                    }
                    Err(error) => {
                        drop(send.send(error));
                        break;
                    }
                }
                if !matches!(
                    stopped.recv_timeout(interval),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    break;
                }
            }
        });
        Self {
            stop,
            result,
            thread: Some(thread),
        }
    }

    pub(crate) fn check(&self) -> Result<()> {
        match self.result.try_recv() {
            Ok(error) => Err(error),
            Err(_) => Ok(()),
        }
    }

    pub(crate) fn finish(mut self) -> Result<()> {
        let _disconnected = self.stop.send(()).is_err();
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_panic| anyhow::anyhow!("lease renewal thread panicked"))?;
        }
        match self.result.try_recv() {
            Ok(error) => Err(error),
            Err(_) => Ok(()),
        }
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        let _disconnected = self.stop.send(()).is_err();
        if let Some(thread) = self.thread.take() {
            drop(thread.join());
        }
    }
}

#[cfg(test)]
#[path = "tests/lease_tests.rs"]
mod tests;
