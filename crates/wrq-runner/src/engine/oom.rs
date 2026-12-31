//! Best-effort Linux cgroup v2 evidence, retained before the runtime removes the cgroup.
//! The observer only reads cgroups; its thread is stopped and joined with the runner.

use crate::docker::Container;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub(crate) struct Observer {
    state: Arc<Mutex<State>>,
    thread: Option<JoinHandle<()>>,
}

struct Watch {
    directory: PathBuf,
    events: Option<PathBuf>,
    docker_events: [PathBuf; 2],
}

impl Watch {
    fn new(directory: &Path, root: &Path, id: &str) -> Self {
        Self {
            directory: directory.into(),
            events: None,
            docker_events: [
                root.join(format!("system.slice/docker-{id}.scope/memory.events")),
                root.join(format!("docker/{id}/memory.events")),
            ],
        }
    }
}

struct State {
    root: Option<PathBuf>,
    watches: BTreeMap<String, Watch>,
    stopped: bool,
    /// When the cgroup tree was last searched for a container group.
    located_at: Option<Instant>,
    descendants: Option<u64>,
}

/// Retry interval for a missing group when the cgroup tree has not changed.
const LOCATE_EVERY: Duration = Duration::from_millis(250);

impl Observer {
    pub(crate) fn new(root: Option<PathBuf>) -> Self {
        let state = Arc::new(Mutex::new(State {
            root,
            watches: BTreeMap::new(),
            stopped: false,
            located_at: None,
            descendants: None,
        }));
        let shared = Arc::clone(&state);
        let thread = state
            .lock()
            .expect("observer state")
            .root
            .as_ref()
            .and_then(|_| {
                thread::Builder::new()
                    .name("wrq-oom".into())
                    .spawn(move || loop {
                        let watching = {
                            let mut state = shared.lock().expect("observer state");
                            if state.stopped {
                                break;
                            }
                            state.sample(false);
                            !state.watches.is_empty()
                        };
                        // With nothing to watch it sleeps until `observe` or the drop wakes it
                        // (: it woke every 2 ms for nothing).
                        if watching {
                            thread::park_timeout(Duration::from_millis(2));
                        } else {
                            thread::park();
                        }
                    })
                    .ok()
            });
        Self { state, thread }
    }

    pub(crate) fn observe(&self, directory: &Path, containers: &mut [Container]) {
        let mut state = self.state.lock().expect("observer state");
        let State {
            root: Some(root),
            watches,
            ..
        } = &mut *state
        else {
            return;
        };
        for container in containers.iter() {
            // Full runtime IDs are also safe evidence filenames and exact cgroup selectors.
            if container.id.len() == 64 && container.id.bytes().all(|b| b.is_ascii_hexdigit()) {
                watches
                    .entry(container.id.clone())
                    .or_insert_with(|| Watch::new(directory, root, &container.id));
            }
        }
        state.sample(true);
        for container in containers {
            container.kernel_oom = retained(directory, &container.id);
        }
        if let Some(thread) = &self.thread {
            thread.thread().unpark();
        }
    }

    pub(crate) fn forget(&self, directory: &Path) {
        self.state
            .lock()
            .expect("observer state")
            .watches
            .retain(|_, watch| watch.directory != directory);
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        self.state.lock().expect("observer state").stopped = true;
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            drop(thread.join());
        }
    }
}

impl State {
    /// Read watched groups and discover newly created ones without walking an idle tree.
    fn sample(&mut self, locate_now: bool) {
        let Some(root) = &self.root else {
            return;
        };
        // Compose create registers IDs before start creates their cgroups.
        // Probe Docker's exact systemd and cgroupfs paths on every sample: a
        // container can start, OOM and disappear between two tree searches.
        for watch in self.watches.values_mut().filter(|w| w.events.is_none()) {
            watch.events = watch
                .docker_events
                .iter_mut()
                .find(|p| p.is_file())
                .map(std::mem::take);
        }
        if self.watches.values().any(|watch| watch.events.is_none()) {
            // The daemon can choose a parent not exposed by container inspect.
            // cgroup v2 reports new descendants even under a nested custom parent.
            let count = descendant_count(root);
            let changed = count != self.descendants;
            self.descendants = count;
            if locate_now
                || changed
                || self
                    .located_at
                    .is_none_or(|at| at.elapsed() >= LOCATE_EVERY)
            {
                let missing = self
                    .watches
                    .iter()
                    .filter(|(_, watch)| watch.events.is_none())
                    .map(|(id, _)| id.clone())
                    .collect();
                self.located_at = Some(Instant::now());
                for (id, path) in locate(root, &missing) {
                    if let Some(watch) = self.watches.get_mut(&id) {
                        watch.events = Some(path.join("memory.events"));
                    }
                }
            }
        }
        self.watches.retain(|id, watch| {
            if retained(&watch.directory, id) {
                return false;
            }
            let text = watch
                .events
                .as_ref()
                .and_then(|path| fs::read_to_string(path).ok());
            !text.is_some_and(|text| killed(&text) && persist(&watch.directory, id, &text).is_ok())
        });
    }
}

fn descendant_count(root: &Path) -> Option<u64> {
    let stat = fs::read_to_string(root.join("cgroup.stat")).ok()?;
    stat.lines()
        .find_map(|line| line.strip_prefix("nr_descendants ")?.parse().ok())
}

/// The cgroup directory of each of `ids` found under `root`: its `docker-<id>.scope`,
/// `libpod-<id>.scope` or bare `<id>`.
pub(crate) fn locate(root: &Path, ids: &BTreeSet<String>) -> BTreeMap<String, PathBuf> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while !ids.is_empty() && found.len() < ids.len() {
        let Some(path) = pending.pop() else {
            break;
        };
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let id = name
                .strip_prefix("docker-")
                .or_else(|| name.strip_prefix("libpod-"))
                .and_then(|name| name.strip_suffix(".scope"))
                .unwrap_or(&name);
            if ids.contains(id) {
                found.insert(id.to_owned(), entry.path());
            } else {
                pending.push(entry.path());
            }
        }
    }
    found
}

fn killed(text: &str) -> bool {
    text.lines().any(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        matches!(fields.as_slice(), ["oom_kill", count] if count.parse::<u64>().is_ok_and(|n| n > 0))
    })
}

fn retained(directory: &Path, id: &str) -> bool {
    let evidence = directory.join("oom");
    // A crash after rename may precede its directory sync. Complete publication before use.
    fs::read_to_string(evidence.join(id)).is_ok_and(|text| {
        killed(&text)
            && File::open(evidence)
                .and_then(|directory| directory.sync_all())
                .is_ok()
    })
}

fn persist(directory: &Path, id: &str, text: &str) -> io::Result<()> {
    persist_with_sync(directory, id, text, File::sync_all)
}

fn persist_with_sync(
    directory: &Path,
    id: &str,
    text: &str,
    sync: impl Fn(&File) -> io::Result<()>,
) -> io::Result<()> {
    let evidence = directory.join("oom");
    fs::create_dir_all(&evidence)?;
    sync(&File::open(directory)?)?;
    // Incomplete snapshots and failed file syncs never reach the path readers consume.
    let mut file = tempfile::NamedTempFile::new_in(&evidence)?;
    file.write_all(text.as_bytes())?;
    sync(file.as_file())?;
    let target = evidence.join(id);
    drop(file.persist(&target).map_err(|error| error.error)?);
    let result = File::open(evidence).and_then(|directory| sync(&directory));
    if result.is_err() {
        drop(fs::remove_file(target));
    }
    result
}

#[cfg(test)]
#[path = "tests/oom_tests.rs"]
mod tests;
