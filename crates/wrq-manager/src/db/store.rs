//! One commit holds the queue, ledger and results together. SQLite is the default implementation;
//! a different implementation must pass the same round-trip/replacement conformance checks.
use crate::{relational, HistoryUse, RunEntry, RunKey, State, StoredRun};
use anyhow::{Context, Result};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, thiserror::Error)]
#[error("open the ledger database {}: {source:#}", path.display())]
struct OpenError {
    path: PathBuf,
    source: anyhow::Error,
}

/// Maximum historical ended jobs kept resident in `State::jobs` in RAM.
/// Older ended jobs remain in SQLite `ended_jobs` and are queried on demand.
pub(crate) const MAX_IN_MEMORY_ENDED: usize = 128;

/// Atomic snapshot storage. The service is the sole writer. A failed save must preserve the last
/// committed snapshot; load must never expose a partial save.
pub trait Store {
    /// Read the last committed state, or none for a new store.
    fn load(&self) -> Result<Option<State>>;
    /// Resolve a job by id, using the durable ended record unless the current job has newer changes.
    fn job_by_id(
        &self,
        id: &str,
        current: Option<&Arc<crate::Job>>,
    ) -> Result<Option<Arc<crate::Job>>>;
    /// Whether this ended job is the copy already committed to the ended-job table.
    fn durable_ended(&self, job: &Arc<crate::Job>) -> bool;
    /// Replace the whole state durably and atomically.
    fn save(&mut self, state: &State) -> Result<()>;
    /// Logical bytes of changed record columns in the most recent save, without SQL overhead.
    fn last_save_bytes(&self) -> u64;
    /// Append once per attempt; the owning run controls retention across resumes.
    fn append_level(
        &mut self,
        owner: &str,
        attempt: &str,
        sequence: u64,
        record: &wrq_runner::LevelRecord,
        cap: usize,
    ) -> Result<()>;
    /// Read samples in sequence order.
    fn levels(&self, run: &str) -> Result<Vec<(u64, wrq_runner::LevelRecord)>>;
    /// The last sequence stored for a run, kept after its rows were merged; zero for none.
    fn acknowledged(&self, run: &str) -> Result<u64>;
    /// Merge adjacent samples identified by their sequence numbers atomically.
    fn merge_levels(&mut self, run: &str, first: u64, second: u64) -> Result<()>;
    /// Add a settled run's entry and level series, or replace both when the run id is known
    /// (a paused run settling again), atomically.
    fn record_run(&mut self, entry: &RunEntry, series: &[wrq_runner::LevelRecord]) -> Result<()>;
    /// A configuration's runs, most recently ended first. Series are not read.
    fn runs(&self, key: &RunKey) -> Result<Vec<RunEntry>>;
    /// One run's level series, or none for an unknown run.
    fn run_series(&self, run: &str) -> Result<Option<Vec<wrq_runner::LevelRecord>>>;
    /// How many entries and series the history holds, and the bytes they take.
    fn history_use(&self) -> Result<HistoryUse>;
    /// Every stored run with the bytes of its entry and series, for retention.
    fn stored_runs(&self) -> Result<Vec<StoredRun>>;
    /// Delete the series of `runs` and keep their entries, atomically.
    fn drop_series(&mut self, runs: &[String]) -> Result<()>;
    /// Delete the entries of `runs` with their series, atomically.
    fn drop_runs(&mut self, runs: &[String]) -> Result<()>;
    /// Remove an evicted ended job from the store's in-memory diff cache without deleting it from SQLite.
    fn forget_ended_cache(&self, id: &str);
}

/// SQLite snapshot storage, with full durability and atomic transactions.
pub struct SqliteStore(
    rusqlite::Connection,
    RefCell<BTreeMap<String, Arc<crate::Job>>>,
    u64,
    Option<relational::Rows>,
    RefCell<BTreeMap<String, Arc<crate::Job>>>,
);

impl SqliteStore {
    /// Read up to `limit` projected summaries since `since_ms` (inclusive), newest first.
    /// Does not read the full records. Rows pending backfill are not returned.
    pub fn ended_summaries(
        &self,
        filter: crate::EndedJobFilter<'_>,
        since_ms: u64,
        limit: u32,
    ) -> Result<Vec<crate::EndedJobSummary>> {
        crate::ended_jobs::query(&self.0, filter, since_ms, limit)
    }

    /// Read a runner version's durable history record.
    pub fn runner_version(&self, version: &str) -> Result<Option<crate::VersionRecord>> {
        crate::version_history::get(&self.0, version)
    }

    /// Insert or update a runner version record, retaining the latest 200 rows.
    pub fn record_runner_version(&self, record: &crate::VersionRecord) -> Result<()> {
        crate::version_history::keep(&self.0, record)
    }

    pub(crate) fn version_build_db(&self) -> &rusqlite::Connection {
        &self.0
    }

    pub(crate) fn import_versions(&self, root: &Path, running: &str) -> Result<()> {
        crate::version_history::import(&self.0, root, running)
    }

    /// Open/create a database at `path` (or `:memory:` for conformance tests).
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_steps(path, |_, _| {})
    }

    pub(crate) fn open_with_steps(
        path: &Path,
        step: impl FnMut(&'static str, Option<usize>),
    ) -> Result<Self> {
        Self::open_inner(path, step).map_err(|source| {
            OpenError {
                path: path.into(),
                source,
            }
            .into()
        })
    }

    pub(crate) fn open_version_build(path: &Path) -> Result<Self> {
        let db = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        check_without_checkpoint(&db, Self::require_schema)?;
        db.execute_batch("PRAGMA synchronous=FULL; PRAGMA wal_autocheckpoint=10000;")?;
        Ok(Self(
            db,
            RefCell::new(BTreeMap::new()),
            0,
            None,
            RefCell::new(BTreeMap::new()),
        ))
    }

    /// Read enrollment before the pool acquires the directory lock, without initializing storage.
    pub fn read_enrolled_hosts(path: &Path) -> Result<crate::EnrolledHosts> {
        if !path.try_exists()? {
            return Ok(crate::EnrolledHosts::default());
        }
        let db = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let tx = db.unchecked_transaction()?;
        if Self::fresh_schema(&tx)? {
            return Ok(crate::EnrolledHosts::default());
        }
        let missing = missing_registration_columns(&tx)?;
        let Some(fields) = relational::STATE.sqlite_read_without(&tx, "1", &missing)? else {
            return Ok(crate::EnrolledHosts::default());
        };
        Ok(relational::decode_state(fields)?.enrolled_hosts)
    }

    pub(crate) fn read_versions_now(path: &Path) -> Result<Self> {
        let db = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        Self::require_schema(&db)?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        Ok(Self(
            db,
            RefCell::new(BTreeMap::new()),
            0,
            None,
            RefCell::new(BTreeMap::new()),
        ))
    }

    pub(crate) fn reopen_published(path: &Path) -> Result<Self> {
        let store = Self::open_version_build(path)?;
        Self::configure(&store.0)?;
        Ok(store)
    }

    fn require_schema(connection: &rusqlite::Connection) -> Result<()> {
        let version: u32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        anyhow::ensure!(
            version == crate::LEDGER_SCHEMA,
            "ledger schema {version} is not supported by this build (expected schema {})",
            crate::LEDGER_SCHEMA
        );
        Ok(())
    }

    fn configure(connection: &rusqlite::Connection) -> Result<()> {
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA journal_size_limit=33554432; PRAGMA wal_autocheckpoint=10000; PRAGMA foreign_keys=ON;")?;
        Ok(())
    }

    pub(crate) fn check_existing_schema(path: &Path) -> Result<()> {
        if path.try_exists()? {
            let connection = rusqlite::Connection::open_with_flags(
                path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .with_context(|| format!("inspect ledger {}", path.display()))?;
            Self::fresh_schema(&connection)
                .with_context(|| format!("inspect ledger {}", path.display()))?;
        }
        Ok(())
    }

    fn fresh_schema(connection: &rusqlite::Connection) -> Result<bool> {
        let (version, has_schema): (u32, bool) = connection.query_row(
            "SELECT user_version, EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*')
             FROM pragma_user_version",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        anyhow::ensure!(
            (version == 0 && !has_schema) || version == crate::LEDGER_SCHEMA,
            "ledger schema {version} is not supported; use a fresh database (expected schema {})",
            crate::LEDGER_SCHEMA
        );
        Ok(version == 0)
    }

    fn open_inner(path: &Path, mut step: impl FnMut(&'static str, Option<usize>)) -> Result<Self> {
        let new_database = !path.exists() || path.metadata().is_ok_and(|m| m.len() == 0);
        let mut connection = rusqlite::Connection::open(path)?;
        use rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;
        connection.set_db_config(SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        if Self::fresh_schema(&connection)?
            || !missing_registration_columns(&connection)?.is_empty()
        {
            // SQLite only honors this setting before the first write transaction.
            if new_database {
                connection.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
            }
            step("initialize schema", None);
            let tx =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if Self::fresh_schema(&tx)? {
                for ddl in relational::STATE.ddl().chain(relational::JOBS.ddl()) {
                    tx.execute_batch(&ddl)?;
                }
                tx.execute_batch("CREATE TABLE active_jobs (id TEXT PRIMARY KEY)")?;
                crate::store_history::init(&tx)?;
                crate::version_history::create_schema(&tx)?;
                crate::ended_jobs::create_schema(&tx)?;
                tx.pragma_update(None, "user_version", crate::LEDGER_SCHEMA)?;
            } else {
                // Recheck under the write lock: another opener may already have upgraded.
                for (table, column) in missing_registration_columns(&tx)? {
                    tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} BIGINT"))?;
                }
            }
            tx.commit()?;
        }
        connection.set_db_config(SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false)?;
        Self::configure(&connection)?;
        step("ledger vacuum", None);
        if let Err(error) = vacuum_once(&connection) {
            eprintln!("wrq: state.sqlite vacuum failed: {error:#}");
        }
        Ok(Self(
            connection,
            RefCell::new(BTreeMap::new()),
            0,
            None,
            RefCell::new(BTreeMap::new()),
        ))
    }
}

// An absent or NULL column leaves the saved field unset, so serde preserves the old
// per-job registration mode rather than applying the current host.toml default.
fn missing_registration_columns(
    db: &rusqlite::Connection,
) -> Result<Vec<(&'static str, &'static str)>> {
    let mut query =
        db.prepare("SELECT NOT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)")?;
    let mut missing = Vec::new();
    for (table, column) in relational::registration_columns() {
        if query.query_row([table, column], |row| row.get::<_, bool>(0))? {
            missing.push((table, column));
        }
    }
    Ok(missing)
}

fn check_without_checkpoint<T>(
    db: &rusqlite::Connection,
    check: impl FnOnce(&rusqlite::Connection) -> Result<T>,
) -> Result<T> {
    use rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;

    // Leave checkpointing off when validation fails and the connection is dropped.
    db.set_db_config(SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    let result = check(db)?;
    db.set_db_config(SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false)?;
    Ok(result)
}

fn free_pages_exceed_limit(db: &rusqlite::Connection) -> Result<bool> {
    let free: i64 = db.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
    let pages: i64 = db.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    Ok(free > pages / 5)
}

pub(crate) fn vacuum_skip_line(free: i64, pages: i64) -> String {
    let percent = free.saturating_mul(100).checked_div(pages).unwrap_or(0);
    format!("wrq: vacuum skipped, free pages {percent}%")
}

fn vacuum_once(db: &rusqlite::Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
    )?;
    let marked: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM meta WHERE key='vacuumed_at')",
        [],
        |row| row.get(0),
    )?;
    if marked || !free_pages_exceed_limit(db)? {
        let free = db.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
        let pages = db.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        eprintln!("{}", vacuum_skip_line(free, pages));
        return Ok(());
    }
    let before: i64 = db.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    let page_size: i64 = db.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    db.busy_timeout(std::time::Duration::ZERO)?;
    let checkpoint = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
        row.get::<_, i64>(0)
    });
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    anyhow::ensure!(checkpoint? == 0, "checkpoint is busy");
    db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL; VACUUM;")?;
    let after: i64 = db.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    db.execute(
        "INSERT INTO meta VALUES('vacuumed_at', datetime('now'))",
        [],
    )?;
    eprintln!(
        "wrq: vacuum reclaimed {} MB of {} MB",
        (before - after) * page_size / 1_048_576,
        before * page_size / 1_048_576
    );
    Ok(())
}

/// Run SQLite maintenance on a separate connection, away from the coordinator loop.
pub(crate) fn maintain_sqlite(path: &Path) -> Result<()> {
    let db =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    check_without_checkpoint(&db, SqliteStore::require_schema)?;
    db.busy_timeout(std::time::Duration::ZERO)?;
    db.execute_batch("PRAGMA journal_size_limit=33554432;")?;
    let wal = std::path::PathBuf::from(format!("{}-wal", path.display()));
    let oversized = wal.metadata().is_ok_and(|m| m.len() > 64 * 1024 * 1024);
    let pragma = if oversized {
        "PRAGMA wal_checkpoint(TRUNCATE)"
    } else {
        "PRAGMA wal_checkpoint(PASSIVE)"
    };
    let busy: i64 = db.query_row(pragma, [], |row| row.get(0))?;
    if oversized && busy == 0 {
        eprintln!("wrq: state.sqlite WAL truncated");
    }
    if free_pages_exceed_limit(&db)? {
        db.execute_batch("PRAGMA incremental_vacuum(1000)")?;
    }
    Ok(())
}

impl Store for SqliteStore {
    fn job_by_id(
        &self,
        id: &str,
        current: Option<&Arc<crate::Job>>,
    ) -> Result<Option<Arc<crate::Job>>> {
        // The save baseline contains only ended rows whose complete record is durable.
        // Keep live, dirty and legacy inline records authoritative until their next save.
        if let Some(job) = current.filter(|job| id != job.id || !self.durable_ended(job)) {
            return Ok(Some(Arc::clone(job)));
        }
        read_ended_job(&self.0, id).map(|job| job.map(Arc::new))
    }

    fn durable_ended(&self, job: &Arc<crate::Job>) -> bool {
        self.1
            .borrow()
            .get(&job.id)
            .is_some_and(|saved| Arc::ptr_eq(saved, job))
    }

    fn forget_ended_cache(&self, id: &str) {
        self.1.borrow_mut().remove(id);
    }

    fn load(&self) -> Result<Option<State>> {
        let tx = self.0.unchecked_transaction()?;
        let Some(fields) = relational::STATE.sqlite_read(&tx, "1")? else {
            return Ok(None);
        };
        let mut state = relational::decode_state(fields)?;
        let mut ended = BTreeMap::new();
        let mut active = BTreeMap::new();
        {
            let mut active_query = tx.prepare("SELECT id FROM active_jobs")?;
            for id in active_query.query_map([], |row| row.get::<_, String>(0))? {
                let id = id?;
                let fields = relational::JOBS
                    .sqlite_read(&tx, &id)?
                    .context("missing active job record")?;
                let job = Arc::new(relational::decode_job(fields, &id, false)?);
                active.insert(id.clone(), Arc::clone(&job));
                state.jobs.entry(id).or_insert(job);
            }
            let mut ended_query =
                tx.prepare("SELECT id FROM ended_jobs ORDER BY ended_ms DESC, id DESC LIMIT ?1")?;
            for id in ended_query.query_map([i64::try_from(MAX_IN_MEMORY_ENDED)?], |row| {
                row.get::<_, String>(0)
            })? {
                let id = id?;
                let job =
                    Arc::new(ended_job_in_snapshot(&tx, &id)?.context("missing ended job record")?);
                anyhow::ensure!(!state.jobs.contains_key(&id), "duplicate job {id}");
                ended.insert(id.clone(), Arc::clone(&job));
                state.jobs.entry(id).or_insert(job);
            }
        }
        tx.commit()?;
        if self.1.borrow().is_empty() {
            *self.1.borrow_mut() = ended;
            *self.4.borrow_mut() = active;
        }
        Ok(Some(state))
    }

    fn save(&mut self, state: &State) -> Result<()> {
        let jobs = JobSnapshot::new(&state.jobs);
        let shell = relational::state_rows(state)?;
        let shell_changed = self.3.as_ref() != Some(&shell);
        let previous_ended = self.1.get_mut();
        let previous_active = self.4.get_mut();
        let ended_deleted: Vec<_> = previous_ended
            .keys()
            .filter(|id| !jobs.ended.contains_key(*id))
            .collect();
        let active_deleted: Vec<_> = previous_active
            .keys()
            .filter(|id| !jobs.active.contains_key(*id))
            .collect();
        let bytes = {
            let mut changed = jobs
                .changes_since(previous_active, previous_ended)
                .peekable();
            if shell_changed
                || !ended_deleted.is_empty()
                || !active_deleted.is_empty()
                || changed.peek().is_some()
            {
                let mut bytes = 0;
                let transaction = self
                    .0
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                for id in ended_deleted {
                    transaction.execute("DELETE FROM ended_jobs WHERE id=?1", [id])?;
                    relational::JOBS.sqlite_delete(&transaction, id)?;
                }
                if self.3.is_none() {
                    reconcile_active_jobs(&transaction, &jobs.active)?;
                } else {
                    for id in active_deleted {
                        delete_active_job(&transaction, id)?;
                    }
                }
                for change in changed {
                    let (id, job, rows) = change?;
                    relational::JOBS.sqlite_write(&transaction, id, &rows)?;
                    if job.phase == wrq_runner::Phase::Ended {
                        crate::ended_jobs::project(&transaction, job)?;
                    } else {
                        // A historical job may not be resident in the bounded ended cache.
                        transaction.execute("DELETE FROM ended_jobs WHERE id=?1", [id])?;
                        transaction
                            .execute("INSERT OR IGNORE INTO active_jobs VALUES (?1)", [id])?;
                    }
                    bytes += rows.bytes();
                }
                if shell_changed {
                    relational::STATE.sqlite_write(&transaction, "1", &shell)?;
                    bytes += shell.bytes();
                }
                transaction.commit()?;
                bytes
            } else {
                0
            }
        };
        *previous_ended = jobs.ended;
        *previous_active = jobs.active;
        self.2 = bytes;
        self.3 = Some(shell);
        Ok(())
    }

    fn last_save_bytes(&self) -> u64 {
        self.2
    }

    fn append_level(
        &mut self,
        owner: &str,
        run: &str,
        sequence: u64,
        record: &wrq_runner::LevelRecord,
        cap: usize,
    ) -> Result<()> {
        anyhow::ensure!(cap > 0, "level series cap must be positive");
        let tx = self.0.transaction()?;
        let sequence = i64::try_from(sequence)?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO level_seen VALUES (?1, ?2, ?3)",
            rusqlite::params![run, sequence, owner],
        )?;
        if inserted != 0 {
            crate::store_history::save_level(&tx, run, sequence, record)?;
            let cap = i64::try_from(cap).unwrap_or(i64::MAX);
            while crate::store_history::exceeds_cap(&tx, run, cap)? {
                let rows = read_levels(&tx, run, 0, 2)?;
                let [(first, older), (second, later)] = rows.as_slice() else {
                    anyhow::bail!("level series exceeds cap without a merge pair");
                };
                replace_levels(&tx, run, *first, *second, older, later)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn levels(&self, run: &str) -> Result<Vec<(u64, wrq_runner::LevelRecord)>> {
        read_levels(&self.0, run, 0, i64::MAX)
    }

    fn acknowledged(&self, run: &str) -> Result<u64> {
        // Sequences are stored as non-negative integers, so the magnitude is the value.
        let sql = "SELECT COALESCE(MAX(sequence), 0) FROM level_seen WHERE run=?1";
        let last: i64 = self.0.query_row(sql, [run], |row| row.get(0))?;
        Ok(last.unsigned_abs())
    }

    fn merge_levels(&mut self, run: &str, first: u64, second: u64) -> Result<()> {
        let tx = self
            .0
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        merge(&tx, run, first, second)?;
        tx.commit()?;
        Ok(())
    }

    fn record_run(&mut self, entry: &RunEntry, series: &[wrq_runner::LevelRecord]) -> Result<()> {
        let tx = self.0.transaction()?;
        crate::store_history::record(&tx, entry, series)?;
        tx.commit()?;
        Ok(())
    }

    fn runs(&self, key: &RunKey) -> Result<Vec<RunEntry>> {
        crate::store_history::runs(&self.0, key)
    }

    fn run_series(&self, run: &str) -> Result<Option<Vec<wrq_runner::LevelRecord>>> {
        crate::store_history::series(&self.0, run)
    }

    fn history_use(&self) -> Result<HistoryUse> {
        crate::store_history::used(&self.0)
    }

    fn stored_runs(&self) -> Result<Vec<StoredRun>> {
        crate::store_history::stored(&self.0)
    }

    fn drop_series(&mut self, runs: &[String]) -> Result<()> {
        let tx = self.0.transaction()?;
        crate::store_history::drop(&tx, "run_series", runs)?;
        tx.commit()?;
        Ok(())
    }

    fn drop_runs(&mut self, runs: &[String]) -> Result<()> {
        let tx = self.0.transaction()?;
        for owner in runs {
            tx.execute(
                "DELETE FROM levels WHERE run IN (SELECT run FROM level_seen WHERE owner=?1)",
                [owner],
            )?;
            tx.execute("DELETE FROM level_seen WHERE owner=?1", [owner])?;
        }
        crate::store_history::drop(&tx, "run_history", runs)?;
        tx.commit()?;
        Ok(())
    }
}

// The first save has no previous snapshot from which to compute deletions.
fn reconcile_active_jobs(
    db: &rusqlite::Connection,
    active: &BTreeMap<String, Arc<crate::Job>>,
) -> Result<()> {
    let mut query = db.prepare_cached("SELECT id FROM active_jobs")?;
    let mut stale = Vec::new();
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let id = row.get_ref(0)?.as_str()?;
        if !active.contains_key(id) {
            stale.push(id.to_owned());
        }
    }
    for id in stale {
        delete_active_job(db, &id)?;
    }
    Ok(())
}

fn delete_active_job(db: &rusqlite::Connection, id: &str) -> Result<()> {
    db.execute("DELETE FROM active_jobs WHERE id=?1", [id])?;
    relational::JOBS.sqlite_delete(db, id)
}

type JobMap = BTreeMap<String, Arc<crate::Job>>;

/// The next save caches. Both stores install them only after the transaction commits.
pub(crate) struct JobSnapshot {
    pub(crate) active: JobMap,
    pub(crate) ended: JobMap,
}

impl JobSnapshot {
    pub(crate) fn new(jobs: &JobMap) -> Self {
        let (active, ended) = jobs
            .iter()
            .map(|(id, job)| (id.clone(), Arc::clone(job)))
            .partition(|(_, job)| job.phase != wrq_runner::Phase::Ended);
        Self { active, ended }
    }

    pub(crate) fn changes_since<'a>(
        &'a self,
        active: &'a JobMap,
        ended: &'a JobMap,
    ) -> impl Iterator<Item = Result<(&'a str, &'a crate::Job, relational::Rows)>> {
        changed_job_rows(active, &self.active).chain(changed_job_rows(ended, &self.ended))
    }
}

/// Encode one job at a time so a bulk save never holds the whole ledger's SQL rows.
fn changed_job_rows<'a>(
    previous: &'a JobMap,
    current: &'a JobMap,
) -> impl Iterator<Item = Result<(&'a str, &'a crate::Job, relational::Rows)>> {
    current
        .iter()
        .map(move |(id, job)| {
            let old = previous.get(id);
            if old.is_some_and(|old| Arc::ptr_eq(old, job)) {
                return Ok(None);
            }
            let rows = relational::job_rows(job)?;
            if let Some(old) = old {
                if rows == relational::job_rows(old)? {
                    return Ok(None);
                }
            }
            Ok(Some((id.as_str(), job.as_ref(), rows)))
        })
        .filter_map(Result::transpose)
}

fn read_ended_job(db: &rusqlite::Connection, id: &str) -> Result<Option<crate::Job>> {
    let tx = db.unchecked_transaction()?;
    let job = ended_job_in_snapshot(&tx, id)?;
    tx.commit()?;
    Ok(job)
}

pub(crate) fn ended_job_in_snapshot(
    db: &rusqlite::Connection,
    id: &str,
) -> Result<Option<crate::Job>> {
    let indexed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ended_jobs WHERE id=?1)",
        [id],
        |row| row.get(0),
    )?;
    if !indexed {
        return Ok(None);
    }
    let fields = relational::JOBS
        .sqlite_read(db, id)?
        .context("missing ended job record")?;
    relational::decode_job(fields, id, true).map(Some)
}

#[cfg(test)]
pub(crate) fn save_ended_job(db: &rusqlite::Connection, job: &crate::Job) -> Result<()> {
    relational::JOBS.sqlite_write(db, &job.id, &relational::job_rows(job)?)?;
    crate::ended_jobs::project(db, job)
}

fn read_levels(
    db: &rusqlite::Connection,
    run: &str,
    from: i64,
    limit: i64,
) -> Result<Vec<(u64, wrq_runner::LevelRecord)>> {
    static SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!(
            "SELECT sequence, {} FROM levels WHERE run=?1 AND sequence>=?2 ORDER BY sequence LIMIT ?3",
            crate::store_history::LEVEL_COLUMNS.trim_end_matches(", ")
        )
    });
    let mut query = db.prepare_cached(&SQL)?;
    let mut rows = query.query(rusqlite::params![run, from, limit])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let sequence = u64::try_from(row.get::<_, i64>(0)?)?;
        out.push((sequence, crate::store_history::decode_level(row, 1)?));
    }
    Ok(out)
}

fn merge(
    db: &rusqlite::Connection,
    run: &str,
    first_sequence: u64,
    second_sequence: u64,
) -> Result<()> {
    let rows = read_levels(db, run, i64::try_from(first_sequence)?, 2)?;
    let [(first, older), (second, later)] = rows.as_slice() else {
        anyhow::bail!("level records must be adjacent");
    };
    anyhow::ensure!(
        (*first, *second) == (first_sequence, second_sequence),
        "level records must be adjacent"
    );
    replace_levels(db, run, *first, *second, older, later)
}

fn replace_levels(
    db: &rusqlite::Connection,
    run: &str,
    first: u64,
    second: u64,
    older: &wrq_runner::LevelRecord,
    later: &wrq_runner::LevelRecord,
) -> Result<()> {
    crate::store_history::save_level(db, run, i64::try_from(second)?, &merged(older, later))?;
    db.execute(
        "DELETE FROM levels WHERE run=?1 AND sequence=?2",
        rusqlite::params![run, i64::try_from(first)?],
    )?;
    Ok(())
}

/// The row that replaces two adjacent rows: the later one, covering both depth ranges.
pub(crate) fn merged(
    first: &wrq_runner::LevelRecord,
    second: &wrq_runner::LevelRecord,
) -> wrq_runner::LevelRecord {
    let mut row = second.clone();
    row.from_depth = first.from_depth;
    row.size = row.size.saturating_add(first.size);
    row.resumes = row.resumes.saturating_add(first.resumes);
    row.merged = true;
    row
}
