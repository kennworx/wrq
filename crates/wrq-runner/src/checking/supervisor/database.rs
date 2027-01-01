//! Immutable inputs for one supervisor invocation. The runner also reads the timing columns
//! directly on every poll, without loading the history of previous attempts.
mod facts;

use super::{Engine, ExecRequest, QuintPrepare, Recovery};
use crate::{series::rows, snapshot_db};
use rusqlite::{params, Connection, Result, Row};
use std::{io, path::Path};

const SCHEMA: &str = "
CREATE TABLE execution (
    id INTEGER PRIMARY KEY CHECK(id = 1),
    engine TEXT NOT NULL CHECK(engine IN ('tlx','tlc')),
    spec TEXT NOT NULL, identity TEXT NOT NULL,
    autosymmetry INTEGER NOT NULL CHECK(autosymmetry IN (0,1)),
    cpus INTEGER NOT NULL, memory_mib INTEGER NOT NULL, cap_secs INTEGER NOT NULL,
    disk_cap_bytes INTEGER, prior_running_ms INTEGER NOT NULL,
    recovery_cpus INTEGER, recovery_fingerprint INTEGER,
    simulate INTEGER NOT NULL CHECK(simulate IN (0,1)),
    simulation_depth INTEGER, simulation_num INTEGER, simulation_seed INTEGER,
    continue_on_error INTEGER NOT NULL CHECK(continue_on_error IN (0,1)),
    coverage INTEGER,
    option_count INTEGER NOT NULL, env_count INTEGER NOT NULL, level_count INTEGER NOT NULL,
    quint INTEGER NOT NULL CHECK(quint IN (0,1)),
    CHECK(recovery_cpus IS NOT NULL OR recovery_fingerprint IS NULL),
    CHECK(simulate OR (simulation_depth IS NULL AND simulation_num IS NULL AND simulation_seed IS NULL))
) STRICT;
CREATE TABLE options (position INTEGER PRIMARY KEY, value TEXT NOT NULL) STRICT;
CREATE TABLE environment (name TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;
CREATE TABLE quint (
    id INTEGER PRIMARY KEY CHECK(id = 1), model TEXT NOT NULL, module TEXT NOT NULL,
    init TEXT NOT NULL, step TEXT NOT NULL, temporal TEXT, constraint_name TEXT,
    invariant_count INTEGER NOT NULL
) STRICT;
CREATE TABLE invariants (position INTEGER PRIMARY KEY, value TEXT NOT NULL) STRICT;";

fn invalid(reason: &'static str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        Box::new(io::Error::new(io::ErrorKind::InvalidData, reason)),
    )
}

fn path_text(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| invalid("expected UTF-8 supervisor path"))
}

// Like attempt rows, preserve the high bit for counters that are not ordered in SQL.
fn unsigned(row: &Row<'_>, name: &str) -> Result<u64> {
    Ok(row.get::<_, i64>(name)?.cast_unsigned())
}

fn optional_unsigned(row: &Row<'_>, name: &str) -> Result<Option<u64>> {
    Ok(row.get::<_, Option<i64>>(name)?.map(i64::cast_unsigned))
}

fn flag(row: &Row<'_>, name: &str) -> Result<bool> {
    match row.get::<_, i64>(name)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(invalid("invalid supervisor flag")),
    }
}

fn write_list(db: &Connection, sql: &str, values: &[String]) -> Result<()> {
    if !values.is_empty() {
        let mut stmt = db.prepare(sql)?;
        for (position, value) in values.iter().enumerate() {
            stmt.execute(params![position, value])?;
        }
    }
    Ok(())
}

fn read_list(db: &Connection, sql: &str, count: usize) -> Result<Vec<String>> {
    let mut stmt = db.prepare(sql)?;
    let mut rows = stmt.query([])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        if row.get::<_, usize>(0)? != result.len() {
            return Err(invalid("non-contiguous supervisor list"));
        }
        result.push(row.get(1)?);
    }
    if result.len() != count {
        return Err(invalid("incomplete supervisor list"));
    }
    Ok(result)
}

pub(crate) struct Timing {
    pub(crate) engine: Engine,
    pub(crate) cap_secs: u64,
    pub(crate) prior_running_ms: u64,
    pub(crate) quint: bool,
}

impl Timing {
    fn read(row: &Row<'_>) -> Result<Self> {
        Ok(Self {
            engine: match row.get_ref("engine")?.as_str()? {
                "tlx" => Engine::Tlx,
                "tlc" => Engine::Tlc,
                _ => return Err(invalid("unknown checker engine")),
            },
            cap_secs: unsigned(row, "cap_secs")?,
            prior_running_ms: unsigned(row, "prior_running_ms")?,
            quint: flag(row, "quint")?,
        })
    }
}

impl ExecRequest {
    /// Atomically publish the admitted request for `wrq exec`.
    pub fn publish(&self, path: &Path) -> io::Result<()> {
        snapshot_db::publish(path, |db| {
            db.execute_batch(SCHEMA)?;
            rows::create(db)?;
            let recovery = self.recovery.as_ref();
            let simulation = self.simulate.as_ref();
            db.execute(
                "INSERT INTO execution VALUES (
                    1, :engine, :spec, :identity, :autosymmetry, :cpus, :memory_mib, :cap_secs,
                    :disk_cap_bytes, :prior_running_ms, :recovery_cpus, :recovery_fingerprint,
                    :simulate, :simulation_depth, :simulation_num, :simulation_seed,
                    :continue_on_error, :coverage, :option_count, :env_count, :level_count, :quint)",
                params![
                    match self.engine { Engine::Tlx => "tlx", Engine::Tlc => "tlc" },
                    self.spec, self.identity, self.autosymmetry, self.cpus,
                    self.memory_mib.cast_signed(), self.cap_secs.cast_signed(),
                    self.disk_cap_bytes.map(u64::cast_signed), self.prior_running_ms.cast_signed(),
                    recovery.map(|r| r.cpus), recovery.and_then(|r| r.fingerprint).map(u64::cast_signed),
                    simulation.is_some(), simulation.and_then(|s| s.depth),
                    simulation.and_then(|s| s.num).map(u64::cast_signed), simulation.and_then(|s| s.seed),
                    self.continue_on_error, self.coverage, self.options.len(), self.env.len(),
                    self.prior_levels.len(), self.quint.is_some()
                ],
            )?;
            if let Some(q) = &self.quint {
                db.execute(
                    "INSERT INTO quint VALUES (1, ?, ?, ?, ?, ?, ?, ?)",
                    params![
                        path_text(&q.model)?,
                        q.module,
                        q.init,
                        q.step,
                        q.temporal,
                        q.constraint,
                        q.invariants.len()
                    ],
                )?;
                write_list(db, "INSERT INTO invariants VALUES (?, ?)", &q.invariants)?;
            }
            write_list(db, "INSERT INTO options VALUES (?, ?)", &self.options)?;
            if !self.env.is_empty() {
                let mut stmt = db.prepare("INSERT INTO environment VALUES (?, ?)")?;
                for (name, value) in &self.env {
                    stmt.execute([name, value])?;
                }
            }
            for (sequence, level) in (1..).zip(&self.prior_levels) {
                rows::insert(db, sequence, level)?;
            }
            Ok(())
        })
    }

    pub(crate) fn timing(path: &Path) -> io::Result<Timing> {
        snapshot_db::load(path, |db| {
            db.query_row(
                "SELECT engine, cap_secs, prior_running_ms, quint FROM execution WHERE id = 1",
                [],
                Timing::read,
            )
        })
    }

    /// Load the immutable request, including the ordered inputs and prior level history.
    pub fn load(path: &Path) -> io::Result<Self> {
        snapshot_db::load(path, |db| {
            db.query_row("SELECT * FROM execution WHERE id = 1", [], |row| {
                let timing = Timing::read(row)?;
                let env = db
                    .prepare("SELECT name, value FROM environment")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<std::collections::BTreeMap<_, _>>>()?;
                let prior_levels = rows::read(db)?;
                if env.len() != row.get::<_, usize>("env_count")?
                    || prior_levels.len() != row.get::<_, usize>("level_count")?
                {
                    return Err(invalid("incomplete supervisor inputs"));
                }
                Ok(Self {
                    engine: timing.engine,
                    cap_secs: timing.cap_secs,
                    prior_running_ms: timing.prior_running_ms,
                    quint: timing.quint.then(|| read_quint(db)).transpose()?,
                    prior_levels,
                    recovery: match row.get("recovery_cpus")? {
                        Some(cpus) => Some(Recovery {
                            cpus,
                            fingerprint: optional_unsigned(row, "recovery_fingerprint")?,
                        }),
                        None => None,
                    },
                    autosymmetry: flag(row, "autosymmetry")?,
                    spec: row.get("spec")?,
                    options: read_list(
                        db,
                        "SELECT position, value FROM options ORDER BY position",
                        row.get("option_count")?,
                    )?,
                    cpus: row.get("cpus")?,
                    memory_mib: unsigned(row, "memory_mib")?,
                    disk_cap_bytes: optional_unsigned(row, "disk_cap_bytes")?,
                    identity: row.get("identity")?,
                    simulate: if flag(row, "simulate")? {
                        Some(wrq_core::Simulate {
                            depth: row.get("simulation_depth")?,
                            num: optional_unsigned(row, "simulation_num")?,
                            seed: row.get("simulation_seed")?,
                        })
                    } else {
                        None
                    },
                    continue_on_error: flag(row, "continue_on_error")?,
                    coverage: row.get("coverage")?,
                    env,
                })
            })
        })
    }
}

fn read_quint(db: &Connection) -> Result<QuintPrepare> {
    db.query_row("SELECT * FROM quint WHERE id = 1", [], |row| {
        Ok(QuintPrepare {
            model: row.get::<_, String>("model")?.into(),
            module: row.get("module")?,
            init: row.get("init")?,
            step: row.get("step")?,
            invariants: read_list(
                db,
                "SELECT position, value FROM invariants ORDER BY position",
                row.get("invariant_count")?,
            )?,
            temporal: row.get("temporal")?,
            constraint: row.get("constraint_name")?,
        })
    })
}
