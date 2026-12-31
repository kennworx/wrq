use serde::{Deserialize, Serialize};
use std::{fmt, fs, path::Path};

use crate::fallback_pins::STARTUP_FALLBACK_FILE;

pub(crate) fn fallback_history(root: &Path) -> std::io::Result<serde_json::Value> {
    match fs::read(root.join(STARTUP_FALLBACK_FILE)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::Value::Null),
        Err(error) => Err(error),
    }
}

/// A prepared fallback commits only when the source has the matching exclusion marker.
#[must_use]
pub fn startup_fallback_committed(root: &Path, source: &str, message: &str) -> bool {
    crate::version_directory(root, source)
        .ok()
        .and_then(|dir| fs::read_to_string(dir.join("failed")).ok())
        .is_some_and(|marker| marker.strip_suffix('\n') == Some(message))
}

pub(crate) fn fallback_notice(root: &Path) -> Option<String> {
    let history = fallback_history(root).ok()?;
    if let Some(message) = history.get("message").and_then(serde_json::Value::as_str) {
        return Some(message.to_owned());
    }
    ["fallback", "previous_fallback"]
        .into_iter()
        .find_map(|key| {
            let decision = history.get(key)?;
            let message = decision.get("message")?.as_str()?;
            startup_fallback_committed(root, decision.get("source")?.as_str()?, message)
                .then(|| message.to_owned())
        })
}

/// The current startup step, atomically published in `startup.json`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Startup {
    /// Process reporting the step.
    pub pid: u32,
    /// Start identity supplied by a supervising launcher, when available.
    pub token: Option<String>,
    /// Exec identity supplied by a cooperative predecessor, when available.
    pub handover_id: Option<String>,
    /// Version reporting the step.
    pub version: String,
    /// Name of the step.
    pub step: String,
    /// Number completed, when known.
    pub count: Option<usize>,
    /// UTC start of this step.
    #[serde(with = "wrq_core::utc_text")]
    pub since: wrq_core::UnixMillis,
    /// Status of deferred image recording, which does not change readiness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_recording: Option<String>,
}

impl Startup {
    /// Read the current report.
    #[must_use]
    pub fn read(root: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(root.join("startup.json")).ok()?).ok()
    }

    /// Best-effort reporting before readiness; never wait on a log sink.
    pub(crate) fn report(root: &Path, step: &str, count: Option<usize>) {
        let _written = Self::publish(root, step, count);
    }

    pub(crate) fn publish(root: &Path, step: &str, count: Option<usize>) -> anyhow::Result<()> {
        let pid = std::process::id();
        let version = crate::running_version();
        let token = std::env::var(crate::handover::TOKEN_ENV).ok();
        let handover_id = std::env::var(crate::handover::ID_ENV).ok();
        let since = Self::read(root)
            .filter(|old| {
                old.pid == pid
                    && old.token == token
                    && old.handover_id == handover_id
                    && old.version == version
                    && old.step == step
            })
            .map_or_else(crate::service::now_unix, |old| old.since);
        let report = Self {
            pid,
            token,
            handover_id,
            version,
            step: step.into(),
            count,
            since,
            image_recording: None,
        };
        report.write(root)
    }

    pub(crate) fn report_image_recording(root: &Path, status: String) {
        crate::switch_guard::log_startup(root, &status);
        if let Some(mut report) = Self::read(root) {
            report.image_recording = Some(status);
            let _written = report.write(root);
        }
    }

    fn write(&self, root: &Path) -> anyhow::Result<()> {
        let temp = root.join(format!("startup.{}.tmp", self.pid));
        fs::write(&temp, serde_json::to_vec(self)?)?;
        fs::rename(temp, root.join("startup.json"))?;
        Ok(())
    }
}

impl fmt::Display for Startup {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.step)?;
        if let Some(count) = self.count {
            write!(out, " ({count} completed)")?;
        }
        let since = self.since.to_utc_text().ok_or(fmt::Error)?;
        write!(out, ", since {since}")?;
        if let Some(status) = &self.image_recording {
            write!(out, "; {status}")?;
        }
        Ok(())
    }
}
