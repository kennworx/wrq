//! Durable crash-loop tracking for volume starts, separate from deploy and watchdog failures.
#[cfg(test)]
#[path = "tests/launcher_fallback_tests.rs"]
pub(super) mod tests;

use super::{bad_at, candidates, diagnostic, older_schema, preserves_pins, record_failure, Path};
use std::{io, time::Duration};
use wrq_core::version_order as order;
use wrq_manager::{launcher_facts, FallbackDecision as Decision, FallbackHistory as History};

const LIMIT: u8 = 3;
const WINDOW: Duration = Duration::from_secs(90);
pub(super) const GOOD_AFTER: Duration = Duration::from_secs(300);

fn reset(history: &mut History) {
    history.failing.clear();
    history.count = 0;
    history.message = None;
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
    reset(&mut history);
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
        !wrq_manager::version_directory(root, &decision.target)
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
    if history.failing != version || elapsed > WINDOW {
        reset(&mut history);
    }
    if elapsed <= WINDOW {
        version.clone_into(&mut history.failing);
        history.count = history.count.saturating_add(1).min(LIMIT);
    }
    let count = history.count;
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
            reset(&mut history);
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
