//! Durable crash-loop tracking for volume starts, separate from deploy and watchdog failures.
#[cfg(test)]
#[path = "tests/launcher_fallback_tests.rs"]
pub(super) mod tests;

use super::{bad_at, candidates, diagnostic, older_schema, preserves_pins, record_failure, Path};
use serde::{Deserialize, Serialize};
use std::{fs, io, time::Duration};
use wrq_coordinator::{
    launcher_facts, startup_fallback_committed, FallbackPins, STARTUP_FALLBACK_FILE,
};
use wrq_core::version_order as order;

const LIMIT: u8 = 3;
const WINDOW: Duration = Duration::from_secs(90);
pub(super) const GOOD_AFTER: Duration = Duration::from_secs(300);

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct History {
    good: FallbackPins,
    failing: String,
    count: u8,
    message: Option<String>,
    fallback: Option<Decision>,
    previous_fallback: Option<Decision>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Decision {
    source: String,
    target: String,
    message: String,
    ordering_boundary: String,
}

impl Decision {
    fn committed(&self, root: &Path) -> bool {
        startup_fallback_committed(root, &self.source, &self.message)
    }
}

impl History {
    fn read(root: &Path) -> io::Result<Self> {
        match fs::read(root.join(STARTUP_FALLBACK_FILE)) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    fn save(&self, root: &Path) -> io::Result<()> {
        let temp = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer(temp.as_file(), self)?;
        temp.as_file().sync_all()?;
        temp.persist(root.join(STARTUP_FALLBACK_FILE))?;
        Ok(())
    }

    fn committed_fallback(&self, root: &Path) -> Option<&Decision> {
        self.fallback
            .iter()
            .chain(&self.previous_fallback)
            .find(|decision| decision.committed(root))
    }

    fn reset(&mut self) {
        self.failing.clear();
        self.count = 0;
        self.message = None;
    }

    fn failed(&mut self, version: &str, elapsed: Duration) -> u8 {
        if self.failing != version || elapsed > WINDOW {
            self.reset();
        }
        if elapsed <= WINDOW {
            version.clone_into(&mut self.failing);
            self.count = self.count.saturating_add(1).min(LIMIT);
        }
        self.count
    }
}

pub(super) fn ready(root: &Path, version: &str, good: bool) -> io::Result<()> {
    let mut history = History::read(root)?;
    let retired = history.fallback.is_some()
        && history
            .committed_fallback(root)
            .is_none_or(|decision| decision.target != version);
    if !good && history.count == 0 && !retired {
        return Ok(());
    }
    history.reset();
    if retired {
        history.fallback = None;
        history.previous_fallback = None;
    }
    if good {
        let binary = root.join("versions").join(version).join("wrq");
        if let Ok(facts) = launcher_facts(&binary) {
            history.good.enroll(version, &facts);
        }
    }
    history.save(root)
}

pub(super) fn prefer<T>(
    root: &Path,
    versions: &mut Vec<(String, T, u32)>,
) -> io::Result<Option<String>> {
    let history = History::read(root)?;
    let active = history.committed_fallback(root).filter(|decision| {
        !wrq_coordinator::version_directory(root, &decision.target)
            .is_ok_and(|dir| dir.join("failed").exists())
    });
    Ok(active.map(|decision| {
        // Keep newer releases eligible, but do not substitute an unproven older build
        // if the committed target is missing or fails a launch-time check.
        let boundary = order(&decision.ordering_boundary);
        versions.retain(|(name, _, _)| order(name) >= boundary || name == &decision.target);
        decision.target.clone()
    }))
}

pub(super) fn retry_exit(
    root: &Path,
    version: &str,
    elapsed: Duration,
    reason: &str,
    exit: u8,
) -> anyhow::Result<Option<u8>> {
    if failed(root, version, elapsed, reason)? {
        return Ok(None);
    }
    Ok(Some(if exit == 0 { 70 } else { exit }))
}

fn failed(root: &Path, version: &str, elapsed: Duration, reason: &str) -> anyhow::Result<bool> {
    let mut history = History::read(root)?;
    let count = history.failed(version, elapsed);
    let mut message = format!(
        "version {version} exited before readiness ({count}/{LIMIT} rapid failures): {reason}"
    );
    if count == LIMIT {
        let versions = candidates(root)?;
        // Selection computes the bad-marker baseline after omitting failed versions.
        let newest = versions
            .iter()
            .find(|(name, _, _)| name != version)
            .map_or("", |(name, _, _)| name);
        let mut why = "no older known-good version is available".to_owned();
        for (name, binary, schema) in &versions {
            if order(name) >= order(version)
                || !history.good.contains(name)
                || bad_at(&binary.with_file_name("bad"), newest)
                || !preserves_pins(root, binary, name)
            {
                continue;
            }
            if let Some(ledger) = older_schema(root, *schema)? {
                why = format!("known-good version {name} has ledger schema {schema}, but the ledger is at {ledger}");
                continue;
            }
            let message = format!("{message}; falling back to known-good version {name}");
            history.reset();
            // Keep the committed decision readable until the replacement marker is written.
            history.previous_fallback = history.committed_fallback(root).cloned();
            history.fallback = Some(Decision {
                source: version.to_owned(),
                target: name.clone(),
                message: message.clone(),
                ordering_boundary: history
                    .previous_fallback
                    .as_ref()
                    .filter(|decision| decision.target == version)
                    .map_or_else(
                        || version.to_owned(),
                        |decision| decision.ordering_boundary.clone(),
                    ),
            });
            history.save(root)?;
            record_failure(root, version, &message)?;
            return Ok(true);
        }
        message = format!("{message}; keeping {version}: {why}");
    }
    diagnostic(format!("wrq: {message}"));
    history.message = (count == LIMIT).then_some(message);
    history.save(root)?;
    Ok(false)
}
