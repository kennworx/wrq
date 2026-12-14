//! Process-wide shared Tokio runtime for all async I/O.
//!
//! One multi-threaded runtime with one scheduler thread per CPU core serves HTTP,
//! QUIC, Unix-socket proxies, and container event streams without nesting runtimes.

use std::{num::NonZeroUsize, sync::OnceLock, time::Duration};
use tokio::runtime::{Builder, Handle, Runtime};

/// Returns a handle to the single process-wide async I/O runtime.
///
/// The runtime is created lazily on first use with one scheduler thread per
/// available CPU core (`wrq-io`) and a bounded blocking pool whose idle threads
/// exit after 10 seconds.
///
/// # Panics
///
/// Panics if the OS refuses to create the Tokio runtime threads.
#[must_use]
pub fn io_runtime() -> &'static Handle {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            let cores = std::thread::available_parallelism().map_or(2, NonZeroUsize::get);
            Builder::new_multi_thread()
                .worker_threads(cores)
                .max_blocking_threads(64)
                .thread_keep_alive(Duration::from_secs(10))
                .thread_name("wrq-io")
                .enable_all()
                .build()
                .expect("build wrq async I/O runtime")
        })
        .handle()
}

/// Runs `fut` to completion on [`io_runtime()`], safely bridging when called
/// from inside another Tokio runtime (such as a `#[tokio::test]` thread).
///
/// # Panics
///
/// Panics if the bridge thread panics while driving `fut`.
pub fn block_on_io<F>(fut: F) -> F::Output
where
    F: std::future::Future + Send,
    F::Output: Send,
{
    if Handle::try_current().is_ok() {
        std::thread::scope(|scope| {
            scope
                .spawn(|| io_runtime().block_on(fut))
                .join()
                .expect("io_runtime bridge thread finished")
        })
    } else {
        io_runtime().block_on(fut)
    }
}
