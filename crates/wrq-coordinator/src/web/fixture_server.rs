//! Disposable HTTP fixture server for local UI development (`just dev`) and screenshot capture (`just shots`).
//!
//! Binds the coordinator's real `HttpServer` against an in-memory/temp `SqliteStore` without
//! starting a host runner, polling HTTP operations and publishing snapshots in a tight loop until stopped.
use crate::{Coordinator, SqliteStore};
use anyhow::Result;
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

/// Serve the fixture until stopped, reporting the bound address when ready.
pub fn serve(
    mut coordinator: Coordinator<SqliteStore>,
    root: &Path,
    address: &str,
    stop: &AtomicBool,
    ready: impl FnOnce(&str),
) -> Result<()> {
    let mut http = crate::http::HttpServer::bind(address, root, "fixture")?;
    ready(&http.address());
    while !stop.load(Ordering::Relaxed) {
        http.poll(&mut coordinator)?;
        http.publish_list_snapshot(&mut coordinator);
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}
