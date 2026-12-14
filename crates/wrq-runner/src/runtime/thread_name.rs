use std::thread::{Builder, JoinHandle};

/// Spawn a named thread.
///
/// # Panics
///
/// Panics if the name contains a null byte or the operating system cannot start the thread.
pub fn spawn_named<T: Send + 'static>(
    name: impl Into<String>,
    run: impl FnOnce() -> T + Send + 'static,
) -> JoinHandle<T> {
    Builder::new()
        .name(name.into())
        .spawn(run)
        .expect("spawn named thread")
}
