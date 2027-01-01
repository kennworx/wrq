//! Wakes a manager or runner loop after the CLI's stop flag handler runs.
//! Only the self-pipe write runs in signal context; Tokio notifies the waiting loop.

use super::{mpsc, AtomicBool, Result};
use signal_hook::{low_level, SigId};
use std::os::unix::net::UnixStream;
use tokio::io::AsyncReadExt;

/// A service's stop flag and the signals already registered to set it.
#[derive(Clone, Copy)]
pub struct ServiceShutdown<'a> {
    /// May also be set directly by the caller.
    pub flag: &'a AtomicBool,
    /// Empty for callers that do not install process signal handlers.
    pub signals: &'a [i32],
}

#[derive(Default)]
pub(crate) struct Registrations(Vec<SigId>);

impl Drop for Registrations {
    fn drop(&mut self) {
        for id in self.0.drain(..) {
            low_level::unregister(id);
        }
    }
}

impl<'a> ServiceShutdown<'a> {
    pub(crate) fn flag_only(flag: &'a AtomicBool) -> Self {
        Self { flag, signals: &[] }
    }

    pub(crate) fn listen(&self, wake: mpsc::Sender<()>) -> Result<Registrations> {
        let mut registrations = Registrations::default();
        if self.signals.is_empty() {
            return Ok(registrations);
        }
        let (reader, writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        for &signal in self.signals {
            registrations
                .0
                .push(low_level::pipe::register(signal, writer.try_clone()?)?);
        }
        let runtime = wrq_runner::io_runtime();
        let _entered = runtime.enter();
        let mut reader = tokio::net::UnixStream::from_std(reader)?;
        runtime.spawn(async move {
            // Unregistering the writers closes the pipe on a non-signal shutdown.
            if reader.read_u8().await.is_ok() {
                let _sent = wake.send(());
            }
        });
        Ok(registrations)
    }
}

#[cfg(test)]
#[path = "../tests/service_shutdown_tests.rs"]
mod tests;
