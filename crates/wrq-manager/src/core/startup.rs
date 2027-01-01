use serde::{Deserialize, Serialize};
use std::{fmt, fs, path::Path};

use wrq_runner::snapshot_db;

const STARTUP_FILE: &str = "startup.sqlite";

/// A prepared fallback commits only when the source has the matching exclusion marker.
#[must_use]
pub fn startup_fallback_committed(root: &Path, source: &str, message: &str) -> bool {
    crate::version_directory(root, source)
        .ok()
        .and_then(|dir| fs::read_to_string(dir.join("failed")).ok())
        .is_some_and(|marker| marker.strip_suffix('\n') == Some(message))
}

pub(crate) fn fallback_notice(root: &Path) -> Option<String> {
    let history = crate::FallbackHistory::read(root).ok()?;
    if let Some(message) = history.message {
        return Some(message);
    }
    history
        .committed_fallback(root)
        .map(|decision| decision.message.clone())
}

/// The current startup step, atomically published in `startup.sqlite`.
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
        snapshot_db::load(&root.join(STARTUP_FILE), |db| {
            db.query_row(
                "SELECT pid, token, handover_id, version, step, completed, since_ms, image_recording
                 FROM startup WHERE id=1",
                [],
                |row| Ok(Self {
                    pid: row.get(0)?,
                    token: row.get(1)?,
                    handover_id: row.get(2)?,
                    version: row.get(3)?,
                    step: row.get(4)?,
                    count: row.get(5)?,
                    since: wrq_core::UnixMillis::from_millis(row.get::<_, i64>(6)?.cast_unsigned()),
                    image_recording: row.get(7)?,
                })
            )
        })
        .ok()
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
        snapshot_db::publish(&root.join(STARTUP_FILE), |db| {
            db.execute_batch(
                "CREATE TABLE startup(
                id INTEGER PRIMARY KEY CHECK(id=1), pid INTEGER NOT NULL,
                token TEXT, handover_id TEXT, version TEXT NOT NULL, step TEXT NOT NULL,
                completed INTEGER, since_ms INTEGER NOT NULL, image_recording TEXT
            ) STRICT",
            )?;
            db.execute(
                "INSERT INTO startup VALUES(1,?,?,?,?,?,?,?,?)",
                rusqlite::params![
                    self.pid,
                    self.token,
                    self.handover_id,
                    self.version,
                    self.step,
                    self.count,
                    self.since.as_millis().cast_signed(),
                    self.image_recording
                ],
            )?;
            Ok(())
        })?;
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
