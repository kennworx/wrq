//! PostgreSQL storage backend for coordinator durable state, ended jobs, level series, and TLA
//! run history.
//!
//! Implements [`Store`] over a minimal [`PgExecutor`] boundary plus a built-in synchronous
//! PostgreSQL v3.0 wire-protocol client ([`PgWireClient`]) over TCP so the coordinator can store
//! durable state in PostgreSQL without adding external driver crates.

use crate::store::{JobSnapshot, MAX_IN_MEMORY_ENDED};
use crate::{relational, HistoryUse, Job, RunEntry, RunKey, State, Store, StoredRun};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;
use wrq_runner::{LevelRecord, Phase};

#[path = "postgres_wire.rs"]
mod wire;
pub use wire::PgWireClient;

/// Fixed PostgreSQL DDL for coordinator job indexes and run history.
pub const POSTGRES_SCHEMA_SQL: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS wrq_active_jobs (id TEXT PRIMARY KEY)",
    "CREATE TABLE IF NOT EXISTS wrq_ended_jobs (id TEXT PRIMARY KEY, ended_ms BIGINT NOT NULL)",
    "CREATE INDEX IF NOT EXISTS wrq_ended_recent ON wrq_ended_jobs (ended_ms DESC, id DESC)",
    crate::store_history::PG_LEVELS,
    crate::store_history::PG_LEVEL_ACK,
    "CREATE INDEX IF NOT EXISTS wrq_level_owner ON wrq_level_ack(owner)",
    "CREATE TABLE IF NOT EXISTS wrq_level_ranges (
        run TEXT NOT NULL REFERENCES wrq_level_ack(run) ON DELETE CASCADE,
        first_seq BIGINT NOT NULL, last_seq BIGINT NOT NULL, PRIMARY KEY(run, first_seq))",
    crate::store_history::PG_RUNS,
    crate::store_history::PG_RUNS_INDEX,
    crate::store_history::PG_SERIES,
    crate::store_history::PG_SERIES_LEVELS,
];

/// Connection settings for a PostgreSQL server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostgresConfig {
    /// Hostname or IP address.
    pub host: String,
    /// TCP port (default `5432`).
    pub port: u16,
    /// PostgreSQL role / username.
    pub user: String,
    /// Optional password for cleartext authentication.
    pub password: Option<String>,
    /// Database name.
    pub database: String,
}

impl PostgresConfig {
    /// Parse a `postgres://user[:pass]@host[:port]/database` connection URI.
    pub fn parse_url(url: &str) -> Result<Self> {
        let parsed = url::Url::parse(url).with_context(|| format!("parse postgres url `{url}`"))?;
        ensure!(
            matches!(parsed.scheme(), "postgres" | "postgresql"),
            "unsupported postgres scheme `{}`",
            parsed.scheme()
        );
        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| anyhow!("postgres url missing host"))?
            .to_owned();
        let port = parsed.port().unwrap_or(5432);
        let user = if parsed.username().is_empty() {
            "wrq".to_owned()
        } else {
            parsed.username().to_owned()
        };
        let password = parsed.password().map(str::to_owned);
        let database = parsed.path().trim_start_matches('/').to_owned();
        ensure!(!database.is_empty(), "postgres url missing database name");
        Ok(Self {
            host,
            port,
            user,
            password,
            database,
        })
    }

    /// Read PostgreSQL settings from `WRQ_POSTGRES_URL`, if set and non-empty.
    pub fn from_env() -> Result<Option<Self>> {
        Self::from_env_with(|key| std::env::var(key).ok())
    }

    /// Read PostgreSQL settings using a custom environment-variable lookup function.
    pub fn from_env_with(get: impl Fn(&str) -> Option<String>) -> Result<Option<Self>> {
        let Some(url) = get("WRQ_POSTGRES_URL") else {
            return Ok(None);
        };
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        Self::parse_url(trimmed).map(Some)
    }
}

/// Text-encoded SQL parameter passed to [`PgExecutor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PgParam {
    /// SQL `NULL`.
    Null,
    /// UTF-8 text parameter.
    Text(String),
    /// 64-bit signed integer parameter.
    Int(i64),
}

// PostgreSQL TEXT cannot contain NUL. Keep ordinary values directly queryable
// and escape the marker itself so a literal encoded-looking value stays distinct.
const TEXT_ESCAPE: &str = "~wrq:";

impl PgParam {
    pub(super) fn text(value: &str) -> Self {
        if !value.starts_with(TEXT_ESCAPE) && !value.contains('\0') {
            return Self::Text(value.into());
        }
        let mut encoded = String::from(TEXT_ESCAPE);
        STANDARD.encode_string(value, &mut encoded);
        Self::Text(encoded)
    }
}

pub(super) fn decode_text(value: String) -> Result<String> {
    let Some(encoded) = value.strip_prefix(TEXT_ESCAPE) else {
        return Ok(value);
    };
    Ok(String::from_utf8(STANDARD.decode(encoded)?)?)
}

/// Minimal synchronous SQL execution boundary for [`PostgresStore`].
pub trait PgExecutor {
    /// Execute a statement (DDL/DML) with positional `$1..$N` parameters.
    fn execute(&self, sql: &str, params: &[PgParam]) -> Result<u64>;
    /// Execute a query with positional `$1..$N` parameters and return text-decoded rows.
    fn query(&self, sql: &str, params: &[PgParam]) -> Result<Vec<Vec<Option<String>>>>;
}

/// Durable coordinator [`Store`] backed by PostgreSQL via [`PgExecutor`].
pub struct PostgresStore<E: PgExecutor> {
    exec: E,
    ended_cache: RefCell<BTreeMap<String, Arc<Job>>>,
    active_cache: RefCell<BTreeMap<String, Arc<Job>>>,
    last_shell: Option<relational::Rows>,
    last_save_bytes: u64,
}

impl<E: PgExecutor> PostgresStore<E> {
    /// Wrap an executor and ensure the PostgreSQL coordinator schema exists.
    pub fn open(exec: E) -> Result<Self> {
        let legacy = exec.query(
            "SELECT c.relname FROM pg_catalog.pg_class c
             JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
             LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped
             WHERE n.nspname=ANY(pg_catalog.current_schemas(true)) AND (
                c.relname IN ('wrq_state','wrq_level_seen')
                OR (c.relname IN ('wrq_ended_jobs','wrq_level_series','wrq_tla_runs','wrq_level_ack',
                                  'wrq_active_jobs','ledger_state','ledger_job','wrq_tla_series','wrq_tla_series_levels','wrq_level_ranges')
                    AND (n.nspname<>pg_catalog.current_schema()
                         OR a.attname IN ('json','entry_json','series_json','run_id')))) LIMIT 1",
            &[],
        )?;
        ensure!(
            legacy.is_empty(),
            "legacy or shadowed PostgreSQL ledger; use a fresh database or select the owning schema"
        );
        exec.query(
            "SELECT pg_catalog.set_config('search_path', pg_catalog.quote_ident(pg_catalog.current_schema()) || ', pg_temp', false)",
            &[],
        )?;
        pg_transaction(&exec, "BEGIN", || {
            for ddl in relational::STATE.ddl().chain(relational::JOBS.ddl()) {
                exec.execute(&ddl, &[])?;
            }
            // PostgreSQL has no SQLite user_version. Check the required job
            // column inside the schema transaction, before publishing any DDL.
            exec.query("SELECT value__github_ci__kvm FROM ledger_job LIMIT 0", &[])
                .context("incompatible PostgreSQL ledger; use a fresh database")?;
            for ddl in POSTGRES_SCHEMA_SQL {
                exec.execute(ddl, &[])?;
            }
            Ok(())
        })?;
        Ok(Self {
            exec,
            ended_cache: RefCell::new(BTreeMap::new()),
            active_cache: RefCell::new(BTreeMap::new()),
            last_shell: None,
            last_save_bytes: 0,
        })
    }

    fn read_job(&self, id: &str, ended: bool) -> Result<Arc<Job>> {
        let fields = relational::JOBS
            .pg_read(&self.exec, id)?
            .context("missing indexed job")?;
        relational::decode_job(fields, id, ended).map(Arc::new)
    }
}

fn delete_active_job(exec: &impl PgExecutor, id: &str) -> Result<()> {
    exec.execute(
        "DELETE FROM wrq_active_jobs WHERE id=$1",
        &[PgParam::text(id)],
    )?;
    relational::JOBS.pg_delete(exec, id)
}

/// PostgreSQL reuses the record ID parameter across rows. Bound both the SQL
/// statement and the signed 16-bit Bind parameter count.
pub(super) fn insert_pg_rows<'a, T: 'a, I: IntoIterator<Item = PgParam>>(
    exec: &impl PgExecutor,
    prefix: &str,
    key: &str,
    width: usize,
    rows: &'a [T],
    mut values: impl FnMut(usize, &'a T) -> I,
) -> Result<()> {
    use std::fmt::Write as _;

    if rows.is_empty() {
        return Ok(());
    }
    let batch = rows.len().min(128).min((i16::MAX as usize - 1) / width);
    let mut args = Vec::with_capacity(1 + batch * width);
    args.push(PgParam::text(key));
    let mut sql = String::from(prefix);
    for (index, chunk) in rows.chunks(batch).enumerate() {
        if index == 0 || chunk.len() != batch {
            sql.truncate(prefix.len());
            for row in 0..chunk.len() {
                if row != 0 {
                    sql.push(',');
                }
                sql.push_str("($1");
                for col in 0..width {
                    write!(sql, ",${}", row * width + col + 2).expect("write to String");
                }
                sql.push(')');
            }
        }
        args.truncate(1);
        for (ordinal, row) in chunk.iter().enumerate() {
            args.extend(values(index * batch + ordinal, row));
        }
        exec.execute(&sql, &args)?;
    }
    Ok(())
}

fn pg_transaction<T>(
    exec: &impl PgExecutor,
    begin: &str,
    f: impl FnOnce() -> Result<T>,
) -> Result<T> {
    exec.execute(begin, &[])?;
    let result = f().and_then(|value| {
        exec.execute("COMMIT", &[])?;
        Ok(value)
    });
    if result.is_err() {
        let _ = exec.execute("ROLLBACK", &[]);
    }
    result
}

impl<E: PgExecutor> Store for PostgresStore<E> {
    fn load(&self) -> Result<Option<State>> {
        let loaded = pg_transaction(
            &self.exec,
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
            || {
                let Some(fields) = relational::STATE.pg_read(&self.exec, "1")? else {
                    return Ok(None);
                };
                let mut state = relational::decode_state(fields)?;
                let active_rows = self.exec.query("SELECT id FROM wrq_active_jobs", &[])?;
                let ended_rows = self.exec.query(
                    "SELECT id FROM wrq_ended_jobs ORDER BY ended_ms DESC, id DESC LIMIT $1",
                    &[PgParam::Int(i64::try_from(MAX_IN_MEMORY_ENDED)?)],
                )?;
                let mut ended_cache = BTreeMap::new();
                let mut active_cache = BTreeMap::new();
                for (rows, cache, ended) in [
                    (active_rows, &mut active_cache, false),
                    (ended_rows, &mut ended_cache, true),
                ] {
                    for mut row in rows {
                        let id = row.pop().flatten().context("missing indexed job ID")?;
                        let id = decode_text(id)?;
                        let job = self.read_job(&id, ended)?;
                        ensure!(!state.jobs.contains_key(&id), "duplicate job {id}");
                        cache.insert(id.clone(), Arc::clone(&job));
                        state.jobs.entry(id).or_insert(job);
                    }
                }
                Ok(Some((state, ended_cache, active_cache)))
            },
        )?;
        let Some((state, ended, active)) = loaded else {
            return Ok(None);
        };
        *self.ended_cache.borrow_mut() = ended;
        *self.active_cache.borrow_mut() = active;
        Ok(Some(state))
    }

    fn job_by_id(&self, id: &str, current: Option<&Arc<Job>>) -> Result<Option<Arc<Job>>> {
        if let Some(job) = current {
            if job.phase != Phase::Ended {
                return Ok(Some(Arc::clone(job)));
            }
        }
        if let Some(cached) = self.ended_cache.borrow().get(id) {
            return Ok(Some(Arc::clone(cached)));
        }
        let arc = pg_transaction(
            &self.exec,
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
            || {
                let rows = self.exec.query(
                    "SELECT id FROM wrq_ended_jobs WHERE id=$1",
                    &[PgParam::text(id)],
                )?;
                if rows.is_empty() {
                    return Ok(None);
                }
                self.read_job(id, true).map(Some)
            },
        )?;
        let Some(arc) = arc else {
            return Ok(current.cloned());
        };
        self.ended_cache
            .borrow_mut()
            .insert(id.to_owned(), Arc::clone(&arc));
        Ok(Some(arc))
    }

    fn durable_ended(&self, job: &Arc<Job>) -> bool {
        self.ended_cache
            .borrow()
            .get(&job.id)
            .is_some_and(|saved| Arc::ptr_eq(saved, job))
    }

    fn save(&mut self, state: &State) -> Result<()> {
        let jobs = JobSnapshot::new(&state.jobs);
        let shell = relational::state_rows(state)?;
        let shell_changed = self.last_shell.as_ref() != Some(&shell);
        let previous_ended = self.ended_cache.get_mut();
        let previous_active = self.active_cache.get_mut();
        let active_deleted: Vec<_> = previous_active
            .keys()
            .filter(|id| !jobs.active.contains_key(*id))
            .collect();
        let bytes = {
            let mut changed = jobs
                .changes_since(previous_active, previous_ended)
                .peekable();
            if shell_changed || !active_deleted.is_empty() || changed.peek().is_some() {
                pg_transaction(&self.exec, "BEGIN", || {
                    let mut bytes = 0;
                    if self.last_shell.is_none() {
                        let ids = self.exec.query("SELECT id FROM wrq_active_jobs", &[])?;
                        for id in ids.into_iter().filter_map(|mut row| row.pop().flatten()) {
                            let id = decode_text(id)?;
                            if !jobs.active.contains_key(&id) {
                                delete_active_job(&self.exec, &id)?;
                            }
                        }
                    } else {
                        for id in active_deleted {
                            delete_active_job(&self.exec, id)?;
                        }
                    }
                    for change in changed {
                        let (id, job, rows) = change?;
                        relational::JOBS.pg_write(&self.exec, id, &rows)?;
                        if job.phase == Phase::Ended {
                            let ended_ms = i64::try_from(job.ended_ms.unwrap_or(job.submitted_ms))
                                .unwrap_or(i64::MAX);
                            self.exec.execute(
                            "INSERT INTO wrq_ended_jobs (id, ended_ms) VALUES ($1,$2) ON CONFLICT (id) DO UPDATE SET ended_ms=EXCLUDED.ended_ms",
                            &[PgParam::text(id), PgParam::Int(ended_ms)],
                        )?;
                        } else {
                            self.exec.execute(
                                "DELETE FROM wrq_ended_jobs WHERE id=$1",
                                &[PgParam::text(id)],
                            )?;
                            self.exec.execute(
                            "INSERT INTO wrq_active_jobs (id) VALUES ($1) ON CONFLICT (id) DO NOTHING",
                            &[PgParam::text(id)],
                        )?;
                        }
                        bytes += rows.bytes();
                    }
                    if shell_changed {
                        relational::STATE.pg_write(&self.exec, "1", &shell)?;
                        bytes += shell.bytes();
                    }
                    Ok(bytes)
                })?
            } else {
                0
            }
        };
        *previous_ended = jobs.ended;
        *previous_active = jobs.active;
        self.last_shell = Some(shell);
        self.last_save_bytes = bytes;
        Ok(())
    }

    fn last_save_bytes(&self) -> u64 {
        self.last_save_bytes
    }

    fn append_level(
        &mut self,
        owner: &str,
        run: &str,
        sequence: u64,
        record: &LevelRecord,
        cap: usize,
    ) -> Result<()> {
        ensure!(cap > 0, "level series cap must be positive");
        let sequence = i64::try_from(sequence)?;
        let cap = i64::try_from(cap).unwrap_or(i64::MAX);
        pg_transaction(&self.exec, "BEGIN", || {
            // Serialize receipt and compaction on the attempt, even on its first append.
            self.exec.execute(
                "INSERT INTO wrq_level_ack (run, owner, last_sequence) VALUES ($1, $2, $3)
                 ON CONFLICT (run) DO UPDATE SET last_sequence =
                    CASE WHEN EXCLUDED.last_sequence > wrq_level_ack.last_sequence
                         THEN EXCLUDED.last_sequence ELSE wrq_level_ack.last_sequence END",
                &[
                    PgParam::text(run),
                    PgParam::text(owner),
                    PgParam::Int(sequence),
                ],
            )?;
            if self.mark_received(run, sequence)? {
                self.save_level(run, sequence, record)?;
                let cap_args = [PgParam::text(run), PgParam::Int(cap)];
                while !self
                    .exec
                    .query(
                        "SELECT 1 FROM wrq_level_series WHERE run=$1 ORDER BY sequence LIMIT 1 OFFSET $2",
                        &cap_args,
                    )?
                    .is_empty()
                {
                    let rows = self.read_levels(run, 0, 2)?;
                    let [(first, older), (second, later)] = rows.as_slice() else {
                        bail!("level series exceeds cap without a merge pair");
                    };
                    self.replace_levels(run, *first, *second, older, later)?;
                }
            }
            Ok(())
        })
    }

    fn levels(&self, run: &str) -> Result<Vec<(u64, LevelRecord)>> {
        self.read_levels(run, 0, i64::MAX)
    }

    fn acknowledged(&self, run: &str) -> Result<u64> {
        use crate::store_history::Row;
        let rows = self.exec.query(
            "SELECT COALESCE((SELECT last_sequence FROM wrq_level_ack WHERE run=$1), 0)",
            &[PgParam::text(run)],
        )?;
        let sequence = rows
            .first()
            .context("missing acknowledged sequence")?
            .integer(0)?
            .context("missing acknowledged sequence")?;
        Ok(sequence.try_into()?)
    }

    fn merge_levels(&mut self, run: &str, first: u64, second: u64) -> Result<()> {
        pg_transaction(&self.exec, "BEGIN", || {
            self.exec.query(
                "SELECT last_sequence FROM wrq_level_ack WHERE run=$1 FOR UPDATE",
                &[PgParam::text(run)],
            )?;
            let rows = self.read_levels(run, i64::try_from(first)?, 2)?;
            let [(a, older), (b, later)] = rows.as_slice() else {
                bail!("level records must be adjacent");
            };
            ensure!(
                (*a, *b) == (first, second),
                "level records must be adjacent"
            );
            self.replace_levels(run, first, second, older, later)
        })
    }

    fn record_run(&mut self, entry: &RunEntry, series: &[LevelRecord]) -> Result<()> {
        use crate::store_history::{entry_size, run_values, series_size, POSTGRES};
        pg_transaction(&self.exec, "BEGIN", || {
            let entry_args: Vec<_> = run_values(entry)
                .map(PgParam::from)
                .chain([PgParam::Int(entry_size(entry))])
                .collect();
            self.exec.execute(&POSTGRES.save_entry, &entry_args)?;
            let run = PgParam::text(&entry.run);
            self.exec.execute(
                "DELETE FROM wrq_tla_series WHERE run=$1",
                std::slice::from_ref(&run),
            )?;
            self.exec.execute(
                "INSERT INTO wrq_tla_series (run, series_bytes) VALUES ($1, $2)",
                &[run, PgParam::Int(series_size(&entry.run, series))],
            )?;
            self.append_run_levels(&entry.run, series)
        })
    }

    fn runs(&self, key: &RunKey) -> Result<Vec<RunEntry>> {
        use crate::store_history::{decode_run, POSTGRES};
        let args = [
            PgParam::text(&key.project),
            PgParam::text(&key.job),
            PgParam::text(&key.configuration),
        ];
        self.exec
            .query(&POSTGRES.list_entries, &args)?
            .into_iter()
            .map(decode_run)
            .collect()
    }

    fn run_series(&self, run: &str) -> Result<Option<Vec<LevelRecord>>> {
        use crate::store_history::{decode_level, POSTGRES};
        let rows = self
            .exec
            .query(&POSTGRES.read_series, &[PgParam::text(run)])?;
        let Some(first) = rows.first() else {
            return Ok(None);
        };
        if first.first().is_some_and(Option::is_none) {
            return Ok(Some(Vec::new()));
        }
        rows.into_iter()
            .map(|row| decode_level(row, 0))
            .collect::<Result<_>>()
            .map(Some)
    }

    fn history_use(&self) -> Result<HistoryUse> {
        use crate::store_history::{decode_use, POSTGRES};
        let rows = self.exec.query(&POSTGRES.usage, &[])?;
        decode_use(rows.into_iter().next().context("missing history usage")?)
    }

    fn stored_runs(&self) -> Result<Vec<StoredRun>> {
        use crate::store_history::{decode_stored, POSTGRES};
        self.exec
            .query(&POSTGRES.list_stored, &[])?
            .into_iter()
            .map(decode_stored)
            .collect()
    }

    fn drop_series(&mut self, runs: &[String]) -> Result<()> {
        self.delete_history("DELETE FROM wrq_tla_series WHERE run=$1", runs)
    }

    fn drop_runs(&mut self, runs: &[String]) -> Result<()> {
        pg_transaction(&self.exec, "BEGIN", || {
            for run in runs {
                let args = [PgParam::text(run)];
                self.exec.execute(
                    "DELETE FROM wrq_level_series WHERE run IN (SELECT run FROM wrq_level_ack WHERE owner=$1)",
                    &args,
                )?;
                self.exec
                    .execute("DELETE FROM wrq_level_ack WHERE owner=$1", &args)?;
                self.exec
                    .execute("DELETE FROM wrq_tla_runs WHERE run=$1", &args)?;
            }
            Ok(())
        })
    }

    fn forget_ended_cache(&self, id: &str) {
        self.ended_cache.borrow_mut().remove(id);
    }
}

impl<E: PgExecutor> PostgresStore<E> {
    fn append_run_levels(&self, run: &str, levels: &[LevelRecord]) -> Result<()> {
        use crate::store_history::{level_values, LEVEL_COLUMNS};

        let columns = LEVEL_COLUMNS.trim_end_matches(", ");
        let prefix = format!("INSERT INTO wrq_tla_series_levels (run, ordinal, {columns}) VALUES ");
        let width = LEVEL_COLUMNS.matches(',').count() + 1;
        insert_pg_rows(
            &self.exec,
            &prefix,
            run,
            width,
            levels,
            |ordinal, record| {
                std::iter::once(PgParam::Int(
                    i64::try_from(ordinal).expect("bounded level ordinal"),
                ))
                .chain(level_values(record).map(PgParam::from))
            },
        )
    }

    /// One interval per contiguous stretch of receipts, independent of sample compaction.
    fn mark_received(&self, run: &str, sequence: i64) -> Result<bool> {
        use crate::store_history::Row as _;
        let bounds = [
            PgParam::text(run),
            PgParam::Int(sequence - 1),
            PgParam::Int(sequence.saturating_add(1)),
        ];
        let rows = self.exec.query(
            "SELECT first_seq, last_seq FROM wrq_level_ranges WHERE run=$1 AND last_seq >= $2 AND first_seq <= $3",
            &bounds,
        )?;
        let (mut first, mut last) = (sequence, sequence);
        for row in &rows {
            let start = row.integer(0)?.context("missing receipt start")?;
            let end = row.integer(1)?.context("missing receipt end")?;
            if (start..=end).contains(&sequence) {
                return Ok(false);
            }
            first = first.min(start);
            last = last.max(end);
        }
        if !rows.is_empty() {
            self.exec.execute(
                "DELETE FROM wrq_level_ranges WHERE run=$1 AND last_seq >= $2 AND first_seq <= $3",
                &bounds,
            )?;
        }
        self.exec.execute(
            "INSERT INTO wrq_level_ranges (run, first_seq, last_seq) VALUES ($1, $2, $3)",
            &[PgParam::text(run), PgParam::Int(first), PgParam::Int(last)],
        )?;
        Ok(true)
    }

    fn save_level(&self, run: &str, sequence: i64, record: &LevelRecord) -> Result<()> {
        use crate::store_history::{level_values, Value, POSTGRES};
        let args: Vec<_> = [Value::text(run), Value::unsigned(sequence as u64)]
            .into_iter()
            .chain(level_values(record))
            .map(PgParam::from)
            .collect();
        self.exec.execute(&POSTGRES.save_level, &args)?;
        Ok(())
    }

    fn read_levels(&self, run: &str, from: i64, limit: i64) -> Result<Vec<(u64, LevelRecord)>> {
        use crate::store_history::{decode_level, Row, LEVEL_COLUMNS};
        static SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
            format!(
            "SELECT sequence, {} FROM wrq_level_series WHERE run=$1 AND sequence >= $2 ORDER BY sequence LIMIT $3",
            LEVEL_COLUMNS.trim_end_matches(", "),
        )
        });
        let args = [PgParam::text(run), PgParam::Int(from), PgParam::Int(limit)];
        self.exec
            .query(&SQL, &args)?
            .into_iter()
            .map(|row| {
                let sequence = row
                    .integer(0)?
                    .context("missing level sequence")?
                    .try_into()?;
                Ok((sequence, decode_level(row, 1)?))
            })
            .collect()
    }

    fn replace_levels(
        &self,
        run: &str,
        first: u64,
        second: u64,
        older: &LevelRecord,
        later: &LevelRecord,
    ) -> Result<()> {
        self.save_level(
            run,
            i64::try_from(second)?,
            &crate::store::merged(older, later),
        )?;
        let args = [PgParam::text(run), PgParam::Int(i64::try_from(first)?)];
        self.exec.execute(
            "DELETE FROM wrq_level_series WHERE run=$1 AND sequence=$2",
            &args,
        )?;
        Ok(())
    }

    fn delete_history(&self, sql: &str, runs: &[String]) -> Result<()> {
        pg_transaction(&self.exec, "BEGIN", || {
            for run in runs {
                self.exec.execute(sql, &[PgParam::text(run)])?;
            }
            Ok(())
        })
    }
}
