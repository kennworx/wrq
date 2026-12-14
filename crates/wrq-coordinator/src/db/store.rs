//! One commit holds the queue, ledger and results together. SQLite is the default implementation;
//! a different implementation must pass the same round-trip/replacement conformance checks.
use crate::{HistoryUse, RunEntry, RunKey, State, StoredRun};
use anyhow::Result;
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
    /// JSON bytes written by the most recent save.
    fn last_save_json_bytes(&self) -> u64;
    /// Append a sequenced sample once, compacting the oldest rows to the cap.
    fn append_level(
        &mut self,
        run: &str,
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
    Option<String>,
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
        db.execute_batch("PRAGMA synchronous=FULL; PRAGMA wal_autocheckpoint=10000;")?;
        Ok(Self(
            db,
            RefCell::new(BTreeMap::new()),
            0,
            None,
            RefCell::new(BTreeMap::new()),
        ))
    }

    pub(crate) fn read_versions_now(path: &Path) -> Result<Self> {
        let db = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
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
        let schema: u32 = store
            .0
            .pragma_query_value(None, "user_version", |row| row.get(0))?;
        anyhow::ensure!(
            schema == crate::LEDGER_SCHEMA,
            "published ledger has unexpected schema {schema}"
        );
        Self::configure(&store.0)?;
        Ok(store)
    }

    fn configure(connection: &rusqlite::Connection) -> Result<()> {
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA journal_size_limit=33554432; PRAGMA wal_autocheckpoint=10000;")?;
        Ok(())
    }

    fn open_inner(path: &Path, mut step: impl FnMut(&'static str, Option<usize>)) -> Result<Self> {
        let new_database = !path.exists() || path.metadata().is_ok_and(|m| m.len() == 0);
        let connection = rusqlite::Connection::open(path)?;
        let schema: u32 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        anyhow::ensure!(
            schema <= crate::LEDGER_SCHEMA,
            "the ledger {} is at schema {schema}, newer than the schema {} this version reads; nothing was changed",
            path.display(),
            crate::LEDGER_SCHEMA
        );
        if new_database {
            connection.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
        }
        Self::configure(&connection)?;
        step("migration", Some(0));
        connection.execute_batch("CREATE TABLE IF NOT EXISTS state (id INTEGER PRIMARY KEY CHECK(id=1), json TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS runner_version_queue (id INTEGER PRIMARY KEY CHECK(id=1), json TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS runner_version_conflicts (job_id TEXT PRIMARY KEY, reason TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS level_seen (run TEXT NOT NULL, sequence INTEGER NOT NULL, PRIMARY KEY(run, sequence));
            CREATE TABLE IF NOT EXISTS levels (run TEXT NOT NULL, sequence INTEGER NOT NULL, json TEXT NOT NULL, PRIMARY KEY(run, sequence));
            CREATE TABLE IF NOT EXISTS attempt_ends (job TEXT NOT NULL, attempt INTEGER NOT NULL, json TEXT NOT NULL, PRIMARY KEY(job, attempt));")?;
        let split: bool = connection.query_row("SELECT COALESCE((SELECT CASE WHEN json_valid(json) THEN json_extract(json, '$.ended_jobs_split') END FROM state WHERE id=1), 0)", [], |row| row.get(0))?;
        let exists: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ended_jobs')",
            [],
            |row| row.get(0),
        )?;
        anyhow::ensure!(!split || exists, "missing ended_jobs table in split ledger");
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS ended_jobs (id TEXT PRIMARY KEY, json TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS active_jobs (id TEXT PRIMARY KEY, json TEXT NOT NULL);",
        )?;
        step("migration", Some(1));
        crate::store_history::migrate(&connection)?;
        step("migration", Some(2));
        crate::version_history::migrate(&connection)?;
        if schema < crate::ended_jobs::SCHEMA {
            crate::ended_jobs::migrate(&connection, schema)?;
        }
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
    let db = rusqlite::Connection::open(path)?;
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
        use rusqlite::OptionalExtension;
        let json: Option<String> = self
            .0
            .query_row("SELECT json FROM state WHERE id=1", [], |row| row.get(0))
            .optional()?;
        let Some(text) = json else { return Ok(None) };
        let mut state: State = serde_json::from_str(&text)?;
        let mut loaded_active = Vec::new();
        {
            let has_active: bool = self.0.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='active_jobs')",
                [],
                |row| row.get(0),
            )?;
            if has_active {
                let mut query = self.0.prepare("SELECT id, json FROM active_jobs")?;
                let rows = query.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (id, json) = row?;
                    let job: crate::Job = serde_json::from_str(&json)?;
                    anyhow::ensure!(
                        job.id == id && job.phase != wrq_runner::Phase::Ended,
                        "invalid active job {id}"
                    );
                    loaded_active.push(id.clone());
                    state.jobs.insert(id, job);
                }
            }
        }
        let mut query = self
            .0
            .prepare("SELECT id, json FROM ended_jobs ORDER BY rowid DESC LIMIT ?1")?;
        let rows = query.query_map([i64::try_from(MAX_IN_MEMORY_ENDED)?], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut loaded_ids = Vec::new();
        for row in rows {
            let (id, json) = row?;
            let job: crate::Job = serde_json::from_str(&json)?;
            anyhow::ensure!(
                job.id == id
                    && job.phase == wrq_runner::Phase::Ended
                    && !state.jobs.contains_key(&id),
                "invalid ended job {id}"
            );
            loaded_ids.push(id.clone());
            state.jobs.insert(id, job);
        }
        let mut legacy_ended = std::collections::BTreeSet::new();
        {
            let mut query = self
                .0
                .prepare("SELECT job, json FROM attempt_ends ORDER BY job, attempt")?;
            let rows = query.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (id, json) = row?;
                let end: wrq_runner::AttemptEnd = serde_json::from_str(&json)?;
                if let Some(job) = state.jobs.get_mut(&id) {
                    if job.phase == wrq_runner::Phase::Ended {
                        legacy_ended.insert(id.clone());
                    }
                    if let Err(index) = job
                        .attempts
                        .binary_search_by_key(&end.attempt, |row| row.attempt)
                    {
                        job.attempts.insert(index, end);
                    }
                }
            }
        }
        if self.1.borrow().is_empty() {
            let snapshot = state.jobs.snapshot();
            *self.1.borrow_mut() = loaded_ids
                .into_iter()
                .filter(|id| !legacy_ended.contains(id))
                .filter_map(|id| snapshot.get(&id).map(|job| (id.clone(), Arc::clone(job))))
                .collect();
            *self.4.borrow_mut() = loaded_active
                .into_iter()
                .filter_map(|id| snapshot.get(&id).map(|job| (id.clone(), Arc::clone(job))))
                .collect();
        }
        Ok(Some(state))
    }

    fn save(&mut self, state: &State) -> Result<()> {
        let snapshot = state.jobs.snapshot();
        let mut active = BTreeMap::new();
        let mut ended = BTreeMap::new();
        for (id, job) in &snapshot {
            if job.phase == wrq_runner::Phase::Ended {
                ended.insert(id.clone(), Arc::clone(job));
            } else {
                active.insert(id.clone(), Arc::clone(job));
            }
        }
        let mut shell = state.clone();
        shell.jobs = crate::Jobs::default();
        let mut shell_json = serde_json::to_string(&shell)?;
        anyhow::ensure!(
            shell_json.ends_with('}'),
            "state must serialize as JSON object"
        );
        shell_json.pop();
        shell_json.push_str(r#","ended_jobs_split":true}"#);
        let shell_changed = self.3.as_deref() != Some(&shell_json);
        let active_changed = ended_changed(&self.4.borrow(), &active)?;
        let ended_changed_flag = ended_changed(&self.1.borrow(), &ended)?;
        if !shell_changed && !active_changed && !ended_changed_flag {
            *self.1.borrow_mut() = ended;
            *self.4.borrow_mut() = active;
            self.2 = 0;
            return Ok(());
        }
        let mut bytes = if shell_changed {
            shell_json.len() as u64
        } else {
            0
        };
        // Take the writer lock before reading: a backfill commit must not strand a read snapshot.
        let transaction = self
            .0
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        save_attempt_ends(&transaction, &snapshot)?;
        for id in self.1.borrow().keys() {
            if !ended.contains_key(id) {
                transaction.execute("DELETE FROM ended_jobs WHERE id=?1", [id])?;
            }
        }
        bytes += sync_active_jobs(&transaction, &self.4.borrow(), &active)?;
        for (id, job) in &ended {
            if self
                .1
                .borrow()
                .get(id)
                .is_some_and(|old| Arc::ptr_eq(old, job))
            {
                continue;
            }
            let record = serde_json::to_string(&**job)?;
            bytes += record.len() as u64;
            transaction.execute("INSERT INTO ended_jobs(id,json) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET json=excluded.json WHERE json != excluded.json", rusqlite::params![id, record])?;
        }
        transaction.execute(
            "INSERT INTO state(id,json) VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET json=excluded.json",
            [&shell_json],
        )?;
        transaction.pragma_update(None, "user_version", crate::LEDGER_SCHEMA)?;
        transaction.commit()?;
        *self.1.borrow_mut() = ended;
        *self.4.borrow_mut() = active;
        self.2 = bytes;
        self.3 = Some(shell_json);
        Ok(())
    }

    fn last_save_json_bytes(&self) -> u64 {
        self.2
    }

    fn append_level(
        &mut self,
        run: &str,
        sequence: u64,
        record: &wrq_runner::LevelRecord,
        cap: usize,
    ) -> Result<()> {
        anyhow::ensure!(cap > 0, "level series cap must be positive");
        let tx = self.0.transaction()?;
        let sequence = i64::try_from(sequence)?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO level_seen VALUES (?1, ?2)",
            rusqlite::params![run, sequence],
        )?;
        if inserted != 0 {
            tx.execute(
                "INSERT INTO levels VALUES (?1, ?2, ?3)",
                rusqlite::params![run, sequence, serde_json::to_string(record)?],
            )?;
            loop {
                let rows = read_levels(&tx, run)?;
                let Some(pair) = rows.first().zip(rows.get(1)) else {
                    break;
                };
                if rows.len() <= cap {
                    break;
                }
                merge(&tx, run, pair.0 .0, pair.1 .0)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn levels(&self, run: &str) -> Result<Vec<(u64, wrq_runner::LevelRecord)>> {
        read_levels(&self.0, run)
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
        crate::store_history::drop(&tx, "run_series", runs)?;
        crate::store_history::drop(&tx, "run_history", runs)?;
        tx.commit()?;
        Ok(())
    }
}

fn sync_active_jobs(
    transaction: &rusqlite::Transaction<'_>,
    previous: &BTreeMap<String, Arc<crate::Job>>,
    active: &BTreeMap<String, Arc<crate::Job>>,
) -> Result<u64> {
    let existing: Vec<String> = {
        let mut query = transaction.prepare_cached("SELECT id FROM active_jobs")?;
        let rows = query.query_map([], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for id in existing {
        if !active.contains_key(&id) {
            transaction.execute("DELETE FROM active_jobs WHERE id=?1", [&id])?;
        }
    }
    let mut bytes = 0u64;
    for (id, job) in active {
        if previous.get(id).is_some_and(|old| Arc::ptr_eq(old, job)) {
            continue;
        }
        let record = if job.attempts.is_empty() {
            serde_json::to_string(&**job)?
        } else {
            let mut trimmed = (**job).clone();
            trimmed.attempts.clear();
            serde_json::to_string(&trimmed)?
        };
        bytes += record.len() as u64;
        transaction.execute(
            "INSERT INTO active_jobs(id,json) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET json=excluded.json WHERE json != excluded.json",
            rusqlite::params![id, record],
        )?;
    }
    Ok(bytes)
}

fn ended_changed(
    old: &BTreeMap<String, Arc<crate::Job>>,
    ended: &BTreeMap<String, Arc<crate::Job>>,
) -> Result<bool> {
    if old.len() != ended.len() {
        return Ok(true);
    }
    for (id, job) in ended {
        match old.get(id) {
            Some(previous) if Arc::ptr_eq(previous, job) => {}
            Some(previous) if serde_json::to_vec(&**previous)? == serde_json::to_vec(&**job)? => {}
            _ => return Ok(true),
        }
    }
    Ok(false)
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
    use rusqlite::OptionalExtension as _;

    // A schema-8 record can still have earlier attempts in the legacy child table.
    let json: Option<String> = db
        .query_row("SELECT json FROM ended_jobs WHERE id=?1", [id], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(json) = json else { return Ok(None) };
    let mut job: crate::Job = serde_json::from_str(&json)?;
    anyhow::ensure!(
        job.id == id && job.phase == wrq_runner::Phase::Ended,
        "invalid ended job {id}"
    );
    {
        let mut query =
            db.prepare_cached("SELECT json FROM attempt_ends WHERE job=?1 ORDER BY attempt")?;
        for row in query.query_map([id], |row| row.get::<_, String>(0))? {
            let end: wrq_runner::AttemptEnd = serde_json::from_str(&row?)?;
            if let Err(index) = job
                .attempts
                .binary_search_by_key(&end.attempt, |row| row.attempt)
            {
                job.attempts.insert(index, end);
            }
        }
    }
    Ok(Some(job))
}

fn save_attempt_ends(
    transaction: &rusqlite::Transaction<'_>,
    snapshot: &BTreeMap<String, Arc<crate::Job>>,
) -> Result<()> {
    let recorded_jobs: Vec<String> = {
        let mut query = transaction.prepare("SELECT DISTINCT job FROM attempt_ends")?;
        let rows = query.query_map([], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for id in recorded_jobs {
        if snapshot
            .get(&id)
            .is_none_or(|job| job.phase == wrq_runner::Phase::Ended)
        {
            transaction.execute("DELETE FROM attempt_ends WHERE job=?1", [&id])?;
        }
    }
    for (id, job) in snapshot {
        if job.phase == wrq_runner::Phase::Ended {
            continue;
        }
        for end in &job.attempts {
            transaction.execute(
                "INSERT INTO attempt_ends(job, attempt, json) VALUES(?1, ?2, ?3) ON CONFLICT(job, attempt) DO UPDATE SET json=excluded.json WHERE json != excluded.json",
                rusqlite::params![id, end.attempt, serde_json::to_string(end)?],
            )?;
        }
    }
    Ok(())
}

fn read_levels(
    db: &rusqlite::Connection,
    run: &str,
) -> Result<Vec<(u64, wrq_runner::LevelRecord)>> {
    let mut query =
        db.prepare("SELECT sequence, json FROM levels WHERE run=?1 ORDER BY sequence")?;
    let rows = query.query_map([run], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    })?;
    rows.map(|row| {
        let (sequence, json) = row?;
        Ok((u64::try_from(sequence)?, serde_json::from_str(&json)?))
    })
    .collect()
}

fn merge(
    db: &rusqlite::Connection,
    run: &str,
    first_sequence: u64,
    second_sequence: u64,
) -> Result<()> {
    let rows = read_levels(db, run)?;
    let pair = rows
        .windows(2)
        .find(|pair| {
            pair.first().is_some_and(|first| first.0 == first_sequence)
                && pair
                    .get(1)
                    .is_some_and(|second| second.0 == second_sequence)
        })
        .ok_or_else(|| anyhow::anyhow!("level records must be adjacent"))?;
    let first = pair
        .first()
        .ok_or_else(|| anyhow::anyhow!("missing first level record"))?;
    let second = pair
        .get(1)
        .ok_or_else(|| anyhow::anyhow!("missing second level record"))?;
    let second = merged(&first.1, &second.1);
    let first_sequence = i64::try_from(first_sequence)?;
    let second_sequence = i64::try_from(second_sequence)?;
    db.execute(
        "UPDATE levels SET json=?3 WHERE run=?1 AND sequence=?2",
        rusqlite::params![run, second_sequence, serde_json::to_string(&second)?],
    )?;
    db.execute(
        "DELETE FROM levels WHERE run=?1 AND sequence=?2",
        rusqlite::params![run, first_sequence],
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
