//! Runs blocking requests on the shared runtime. Publish the outcome before waking
//! the manager so even an immediate pass can collect it without another timer.

use std::{panic::AssertUnwindSafe, sync::mpsc::Sender, thread};
use tokio::sync::oneshot;

pub(crate) struct Background<T>(oneshot::Receiver<thread::Result<T>>);

impl<T: Send + 'static> Background<T> {
    pub(crate) fn spawn(
        wake: Option<Sender<()>>,
        call: impl FnOnce() -> T + Send + 'static,
    ) -> Self {
        let (send, receive) = oneshot::channel();
        wrq_runner::io_runtime().spawn_blocking(move || {
            let outcome = std::panic::catch_unwind(AssertUnwindSafe(call));
            if send.send(outcome).is_ok() {
                if let Some(wake) = wake {
                    let _sent = wake.send(());
                }
            }
        });
        Self(receive)
    }

    pub(crate) fn is_finished(&self) -> bool {
        !self.0.is_empty()
    }

    pub(crate) fn join(mut self) -> thread::Result<T> {
        match self.0.try_recv() {
            Ok(result) => result,
            Err(_) => wrq_runner::block_on_io(self.0).unwrap_or_else(|error| Err(Box::new(error))),
        }
    }
}
