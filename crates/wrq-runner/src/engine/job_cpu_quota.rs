//! Per-attempt cgroup quota managed natively via Podman pods over `podman.sock`.
//! Creates a `no_infra` + `share_parent` pod with attempt-wide CPU and memory limits,
//! attaches all attempt containers to its cgroup parent, and force-removes the pod on cleanup.

use crate::{runner::Result, socket_client, Error, Runner};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    io::Write,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

#[cfg(test)]
#[path = "tests/job_cpu_quota_tests.rs"]
mod tests;

const MARKER: &str = "cpu-quota-slice";
const POD_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Default)]
pub(crate) struct Removals {
    backoff: Mutex<BTreeMap<String, (Instant, Duration)>>,
    queued: Mutex<BTreeSet<String>>,
}

impl Removals {
    pub(crate) fn due(&self, id: &str) -> bool {
        self.backoff
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .is_none_or(|(due, _)| Instant::now() >= *due)
    }

    fn defer(&self, id: &str) -> Duration {
        let mut pending = self
            .backoff
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let delay = pending
            .get(id)
            .map_or(Duration::from_secs(1), |(_, delay)| {
                (*delay * 2).min(Duration::from_secs(60))
            });
        pending.insert(id.into(), (Instant::now() + delay, delay));
        delay
    }

    // The marker persists the obligation. For ordinary attempts, only the quota reaper
    // removes it, and only after durable container cleanup.
    fn remove(&self, dir: &Path, id: &str, expected: &str, socket: Option<&Path>) -> Result<bool> {
        let Some((pod, _)) = read_marker(dir)? else {
            return Ok(true);
        };
        let started = Instant::now();
        if let Some(socket) = socket {
            if pod != expected {
                return Err(Error::Invalid(format!(
                    "unexpected CPU quota pod for attempt {id}"
                )));
            }
            let socket = socket.to_path_buf();
            let pod_owned = pod.clone();
            if let Err(error) = crate::block_on_io(async move {
                socket_client::remove_pod(&socket, &pod_owned, POD_TIMEOUT).await
            }) {
                let delay = self.defer(id);
                eprintln!(
                    "wrq: attempt {id}: CPU quota pod {pod} pending removal after {}ms: {error}; retry in {}s or later",
                    started.elapsed().as_millis(),
                    delay.as_secs()
                );
                return Ok(false);
            }
            eprintln!(
                "wrq: attempt {id}: CPU quota pod {pod} removed in {}ms",
                started.elapsed().as_millis()
            );
        } else {
            eprintln!(
                "wrq: attempt {id}: retiring saved CPU quota pod {pod} without a container socket; the host pod was not removed"
            );
        }
        fs::remove_file(dir.join(MARKER))?;
        self.backoff
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        Ok(true)
    }
}

impl Runner {
    pub(crate) fn quota_pod_name(&self, id: &str) -> String {
        let hash = Sha256::digest(format!("{}/{id}", self.instance));
        format!("wrqquota{hash:x}")
    }

    pub(crate) fn has_cpu_quota_marker(&self, id: &str) -> io::Result<bool> {
        self.directory(id).join(MARKER).try_exists()
    }

    pub(crate) fn queue_cpu_quota_removal(&self, id: &str) -> io::Result<()> {
        if self.has_cpu_quota_marker(id)? {
            self.quota_removals
                .queued
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id.into());
        }
        Ok(())
    }

    /// Retry pod removal for durably cleaned attempts, independently of container admission.
    /// The service calls this from one thread; attempt recovery requeues saved markers.
    pub fn reap_cpu_quotas(&self) {
        let ids = self
            .quota_removals
            .queued
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for id in ids {
            if !self.quota_removals.due(&id) {
                continue;
            }
            match self.remove_cpu_quota(&id) {
                Ok(false) => {}
                Ok(true) => {
                    self.quota_removals
                        .queued
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remove(&id);
                }
                Err(error) => {
                    let delay = self.quota_removals.defer(&id);
                    eprintln!(
                        "wrq: attempt {id}: CPU quota removal: {error}; retry in {}s or later",
                        delay.as_secs()
                    );
                }
            }
        }
    }

    pub(crate) fn remove_cpu_quota(&self, id: &str) -> Result<bool> {
        let socket = socket_client::resolve_socket_path();
        self.quota_removals.remove(
            &self.directory(id),
            id,
            &self.quota_pod_name(id),
            socket.as_deref(),
        )
    }
}

fn read_marker(dir: &Path) -> io::Result<Option<(String, Option<String>)>> {
    let text = match fs::read_to_string(dir.join(MARKER)) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut lines = text.lines();
    let Some(pod) = lines.next().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let cgroup = lines.next().filter(|s| !s.is_empty()).map(str::to_owned);
    Ok(Some((pod.to_owned(), cgroup)))
}

fn write_marker(dir: &Path, contents: &str) -> io::Result<()> {
    let staging = dir.join("cpu-quota-slice.new");
    let mut marker = fs::File::create(&staging)?;
    marker.write_all(contents.as_bytes())?;
    marker.sync_all()?;
    fs::rename(staging, dir.join(MARKER))?;
    fs::File::open(dir)?.sync_all()
}

/// Returns the saved cgroup parent for containers in `dir`, if a quota pod was created.
pub(crate) fn parent(dir: &Path) -> io::Result<Option<String>> {
    Ok(read_marker(dir)?.and_then(|(pod, cgroup)| cgroup.or(Some(pod))))
}

/// Creates a Podman pod with shared CPU and memory limits for the attempt and persists its marker.
/// Returns `Ok(None)` when no container socket is available or the engine lacks the libpod pod API.
pub(crate) fn create(
    dir: &Path,
    pod: &str,
    cpus: u32,
    memory_bytes: u64,
) -> Result<Option<String>> {
    let Some(socket) = socket_client::resolve_socket_path() else {
        return Ok(None);
    };
    // Retain the pod name before calling the engine so crash recovery can clean it up.
    write_marker(dir, pod)?;
    let pod_owned = pod.to_owned();
    let created = crate::block_on_io(async move {
        socket_client::create_pod(
            &socket,
            &pod_owned,
            Some(cpus),
            Some(memory_bytes),
            POD_TIMEOUT,
        )
        .await
    })
    .map_err(|error| Error::Invalid(format!("job quota pod: {error}")))?;
    match created {
        Some(cgroup_parent) => {
            write_marker(dir, &format!("{pod}\n{cgroup_parent}"))?;
            Ok(Some(cgroup_parent))
        }
        None => {
            let _ = fs::remove_file(dir.join(MARKER));
            Ok(None)
        }
    }
}

pub(crate) fn set_compose_parent(doc: &mut serde_norway::Value, slice: &str) {
    if let Some(services) = doc["services"].as_mapping_mut() {
        for (_, service) in services.iter_mut() {
            service["cgroup_parent"] = slice.into();
        }
    }
}
