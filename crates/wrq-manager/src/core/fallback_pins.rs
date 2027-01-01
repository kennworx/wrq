//! The launcher and the build pruner share the known-good list in the startup history.
use rusqlite::{params, Connection};
use std::{io, path::Path};
use wrq_runner::snapshot_db;

/// The state volume's launcher startup history, including its `good` list.
pub const STARTUP_FALLBACK_FILE: &str = "startup-fallback.sqlite";

/// The last two distinct pin-aware builds the launcher has observed staying ready.
#[derive(Debug, Default)]
pub struct FallbackPins(Vec<String>);

impl FallbackPins {
    /// Enroll a healthy volume build using its own `version --check` facts.
    /// A legacy build must not enter the known-good fallback list.
    pub fn enroll(&mut self, version: &str, facts: &crate::Facts) {
        if !facts.retention_pins {
            return;
        }
        self.0.retain(|name| name != version);
        self.0.insert(0, version.to_owned());
        self.0.truncate(2);
    }

    /// Known-good build names, most recent first.
    #[must_use]
    pub fn versions(&self) -> &[String] {
        &self.0
    }

    /// Whether this version is kept by the launcher's known-good list.
    #[must_use]
    pub fn contains(&self, version: &str) -> bool {
        self.0.iter().any(|name| name == version)
    }
}

/// Whether a volume candidate must honor the launcher’s known-good build pins.
///
/// # Errors
/// A present but unreadable or malformed history cannot prove that there are no pins.
pub fn fallback_pins_require_support(root: &Path) -> io::Result<bool> {
    Ok(!read(root)?.0.is_empty())
}

pub(crate) fn read(root: &Path) -> io::Result<FallbackPins> {
    Ok(FallbackHistory::read(root)?.good)
}

/// Crash-loop tracking and the last two fallback decisions for a state volume.
#[derive(Debug, Default)]
pub struct FallbackHistory {
    /// Versions protected from pruning.
    pub good: FallbackPins,
    /// Version whose rapid exits are being counted.
    pub failing: String,
    /// Consecutive rapid failures of that version.
    pub count: u8,
    /// Diagnostic when no fallback was available.
    pub message: Option<String>,
    /// Latest prepared decision.
    pub fallback: Option<FallbackDecision>,
    /// Decision that remains authoritative until the next exclusion commits.
    pub previous_fallback: Option<FallbackDecision>,
}

/// A prepared exclusion, committed by the matching failed marker.
#[derive(Clone, Debug)]
pub struct FallbackDecision {
    /// Build being excluded.
    pub source: String,
    /// Known-good build selected in its place.
    pub target: String,
    /// Exact diagnostic written to the exclusion marker.
    pub message: String,
    /// Keep newer releases eligible across successive fallbacks.
    pub ordering_boundary: String,
}

impl FallbackHistory {
    /// Most recent decision with a matching exclusion marker.
    #[must_use]
    pub fn committed_fallback(&self, root: &Path) -> Option<&FallbackDecision> {
        self.fallback
            .iter()
            .chain(&self.previous_fallback)
            .find(|decision| {
                crate::startup_fallback_committed(root, &decision.source, &decision.message)
            })
    }

    /// Load the launcher history, starting empty only on a fresh volume.
    ///
    /// # Errors
    /// A damaged history cannot establish the absence of a build pin or exclusion.
    pub fn read(root: &Path) -> io::Result<Self> {
        match snapshot_db::load(&root.join(STARTUP_FALLBACK_FILE), Self::load) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            result => result,
        }
    }

    fn load(db: &Connection) -> rusqlite::Result<Self> {
        let (mut history, pins, decisions) = db.query_row(
            "SELECT failing, failures, message, pin_count, decision_count FROM history WHERE id=1",
            [],
            |row| {
                Ok((
                    Self {
                        failing: row.get(0)?,
                        count: row.get(1)?,
                        message: row.get(2)?,
                        ..Self::default()
                    },
                    row.get::<_, usize>(3)?,
                    row.get::<_, usize>(4)?,
                ))
            },
        )?;
        let mut stmt = db.prepare("SELECT position, version FROM pins ORDER BY position")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let version: String = row.get(1)?;
            if row.get::<_, usize>(0)? != history.good.0.len()
                || history.good.0.len() >= 2
                || !crate::volume_version_name(&version)
                || history.good.contains(&version)
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
            history.good.0.push(version);
        }
        let mut stmt = db.prepare("SELECT position, source, target, message, ordering_boundary FROM decisions ORDER BY position")?;
        let mut rows = stmt.query([])?;
        let mut seen = 0;
        while let Some(row) = rows.next()? {
            if row.get::<_, usize>(0)? != seen {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let slot = match seen {
                0 => &mut history.fallback,
                1 => &mut history.previous_fallback,
                _ => return Err(rusqlite::Error::InvalidQuery),
            };
            *slot = Some(FallbackDecision {
                source: row.get(1)?,
                target: row.get(2)?,
                message: row.get(3)?,
                ordering_boundary: row.get(4)?,
            });
            seen += 1;
        }
        if history.good.0.len() != pins || seen != decisions {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(history)
    }

    /// Atomically replace the complete history, including both sides of a pending fallback.
    ///
    /// # Errors
    /// Returns an error when the new snapshot cannot be written or published.
    pub fn save(&self, root: &Path) -> io::Result<()> {
        snapshot_db::publish(&root.join(STARTUP_FALLBACK_FILE), |db| {
            db.execute_batch(
                "CREATE TABLE history(
                    id INTEGER PRIMARY KEY CHECK(id=1), failing TEXT NOT NULL,
                    failures INTEGER NOT NULL CHECK(failures BETWEEN 0 AND 255), message TEXT,
                    pin_count INTEGER NOT NULL CHECK(pin_count BETWEEN 0 AND 2),
                    decision_count INTEGER NOT NULL CHECK(decision_count BETWEEN 0 AND 2)
                ) STRICT;
                CREATE TABLE pins(
                    position INTEGER PRIMARY KEY CHECK(position IN (0,1)), version TEXT NOT NULL UNIQUE
                ) STRICT;
                CREATE TABLE decisions(
                    position INTEGER PRIMARY KEY CHECK(position IN (0,1)),
                    source TEXT NOT NULL, target TEXT NOT NULL, message TEXT NOT NULL,
                    ordering_boundary TEXT NOT NULL
                ) STRICT;"
            )?;
            let decisions = usize::from(self.fallback.is_some())
                + usize::from(self.previous_fallback.is_some());
            db.execute(
                "INSERT INTO history VALUES(1,?,?,?,?,?)",
                params![
                    self.failing,
                    self.count,
                    self.message,
                    self.good.0.len(),
                    decisions
                ],
            )?;
            for (position, version) in self.good.0.iter().enumerate() {
                db.execute("INSERT INTO pins VALUES(?,?)", params![position, version])?;
            }
            for (position, slot) in [&self.fallback, &self.previous_fallback]
                .into_iter()
                .enumerate()
            {
                if let Some(decision) = slot {
                    db.execute(
                        "INSERT INTO decisions VALUES(?,?,?,?,?)",
                        params![
                            position,
                            decision.source,
                            decision.target,
                            decision.message,
                            decision.ordering_boundary
                        ],
                    )?;
                }
            }
            Ok(())
        })
    }
}
