//! PostgreSQL storage backend for coordinator durable state, ended jobs, level series, and TLA
//! run history.
//!
//! Implements [`Store`] over a minimal [`PgExecutor`] boundary plus a built-in synchronous
//! PostgreSQL v3.0 wire-protocol client ([`PgWireClient`]) over TCP so the coordinator can store
//! durable state in PostgreSQL without adding external driver crates.

use crate::store::MAX_IN_MEMORY_ENDED;
use crate::{HistoryUse, Job, RunEntry, RunKey, State, Store, StoredRun};
use anyhow::{anyhow, bail, ensure, Context, Result};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wrq_runner::{LevelRecord, Phase};

/// PostgreSQL DDL for coordinator tables.
pub const POSTGRES_SCHEMA_SQL: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS wrq_state ( \
        id INTEGER PRIMARY KEY, \
        json TEXT NOT NULL \
    )",
    "CREATE TABLE IF NOT EXISTS wrq_ended_jobs ( \
        id TEXT PRIMARY KEY, \
        ended_ms BIGINT NOT NULL, \
        json TEXT NOT NULL \
    )",
    "CREATE TABLE IF NOT EXISTS wrq_level_series ( \
        run_id TEXT NOT NULL, \
        sequence BIGINT NOT NULL, \
        json TEXT NOT NULL, \
        PRIMARY KEY (run_id, sequence) \
    )",
    "CREATE TABLE IF NOT EXISTS wrq_level_ack ( \
        run_id TEXT PRIMARY KEY, \
        last_sequence BIGINT NOT NULL \
    )",
    "CREATE TABLE IF NOT EXISTS wrq_tla_runs ( \
        run_id TEXT PRIMARY KEY, \
        config_key TEXT NOT NULL, \
        ended_ms BIGINT NOT NULL, \
        entry_json TEXT NOT NULL, \
        series_json TEXT \
    )",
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

/// Minimal synchronous SQL execution boundary for [`PostgresStore`].
pub trait PgExecutor {
    /// Execute a statement (DDL/DML) with positional `$1..$N` parameters.
    fn execute(&self, sql: &str, params: &[PgParam]) -> Result<u64>;
    /// Execute a query with positional `$1..$N` parameters and return text-decoded rows.
    fn query(&self, sql: &str, params: &[PgParam]) -> Result<Vec<Vec<Option<String>>>>;
}

/// Synchronous PostgreSQL v3.0 wire-protocol client over TCP.
pub struct PgWireClient {
    stream: Mutex<TcpStream>,
}

impl PgWireClient {
    /// Connect to PostgreSQL over TCP and complete the v3.0 startup handshake.
    pub fn connect(config: &PostgresConfig) -> Result<Self> {
        let addr = format!("{}:{}", config.host, config.port);
        let mut stream =
            TcpStream::connect(&addr).with_context(|| format!("connect postgres {addr}"))?;
        stream.set_read_timeout(Some(Duration::from_secs(15)))?;
        stream.set_write_timeout(Some(Duration::from_secs(15)))?;
        write_startup(&mut stream, &config.user, &config.database)?;
        loop {
            let (tag, payload) = read_backend_message(&mut stream)?;
            match tag {
                b'R' => {
                    let code = read_i32_be(&payload, 0)?;
                    match code {
                        0 => {}
                        3 => {
                            let password = config.password.as_deref().unwrap_or("");
                            let mut body = password.as_bytes().to_vec();
                            body.push(0);
                            write_frontend_message(&mut stream, b'p', &body)?;
                        }
                        other => bail!("unsupported PostgreSQL auth method {other}"),
                    }
                }
                b'S' | b'K' => {}
                b'Z' => break,
                b'E' => bail!(
                    "PostgreSQL startup error: {}",
                    parse_error_message(&payload)
                ),
                other => bail!("unexpected PostgreSQL startup message `{}`", other as char),
            }
        }
        Ok(Self {
            stream: Mutex::new(stream),
        })
    }

    fn exec_extended(&self, sql: &str, params: &[PgParam]) -> Result<Vec<Vec<Option<String>>>> {
        let mut stream = self
            .stream
            .lock()
            .map_err(|_| anyhow!("postgres stream mutex poisoned"))?;
        // Parse unnamed statement.
        let mut parse = Vec::new();
        parse.push(0); // unnamed statement
        parse.extend_from_slice(sql.as_bytes());
        parse.push(0);
        parse.extend_from_slice(&0i16.to_be_bytes()); // let server infer parameter types
        write_frontend_message(&mut stream, b'P', &parse)?;

        // Bind unnamed portal with text parameters and text results.
        let mut bind = Vec::new();
        bind.push(0); // unnamed portal
        bind.push(0); // unnamed statement
        bind.extend_from_slice(&0i16.to_be_bytes()); // all text parameter formats
        let param_count = i16::try_from(params.len()).context("too many SQL parameters")?;
        bind.extend_from_slice(&param_count.to_be_bytes());
        for param in params {
            match param {
                PgParam::Null => bind.extend_from_slice(&(-1i32).to_be_bytes()),
                PgParam::Text(text) => {
                    let len = i32::try_from(text.len()).context("parameter too large")?;
                    bind.extend_from_slice(&len.to_be_bytes());
                    bind.extend_from_slice(text.as_bytes());
                }
                PgParam::Int(value) => {
                    let s = value.to_string();
                    let len = i32::try_from(s.len()).context("parameter too large")?;
                    bind.extend_from_slice(&len.to_be_bytes());
                    bind.extend_from_slice(s.as_bytes());
                }
            }
        }
        bind.extend_from_slice(&0i16.to_be_bytes()); // all text result formats
        write_frontend_message(&mut stream, b'B', &bind)?;

        // Execute unnamed portal (0 = unlimited rows).
        let mut execute = vec![0u8];
        execute.extend_from_slice(&0i32.to_be_bytes());
        write_frontend_message(&mut stream, b'E', &execute)?;

        // Sync.
        write_frontend_message(&mut stream, b'S', &[])?;
        stream.flush()?;

        let mut rows = Vec::new();
        let mut first_error: Option<String> = None;
        loop {
            let (tag, payload) = read_backend_message(&mut stream)?;
            match tag {
                b'1' | b'2' | b'T' | b'C' | b'I' | b'n' | b'N' => {}
                b'D' => rows.push(parse_data_row(&payload)?),
                b'E' => {
                    if first_error.is_none() {
                        first_error = Some(parse_error_message(&payload));
                    }
                }
                b'Z' => break,
                other => bail!("unexpected PostgreSQL message `{}`", other as char),
            }
        }
        if let Some(err) = first_error {
            bail!("PostgreSQL query error: {err}");
        }
        Ok(rows)
    }
}

impl PgExecutor for PgWireClient {
    fn execute(&self, sql: &str, params: &[PgParam]) -> Result<u64> {
        let rows = self.exec_extended(sql, params)?;
        Ok(u64::try_from(rows.len()).unwrap_or(0))
    }

    fn query(&self, sql: &str, params: &[PgParam]) -> Result<Vec<Vec<Option<String>>>> {
        self.exec_extended(sql, params)
    }
}

fn write_startup(stream: &mut TcpStream, user: &str, database: &str) -> Result<()> {
    let mut body = Vec::new();
    body.extend_from_slice(&196_608i32.to_be_bytes()); // protocol 3.0
    body.extend_from_slice(b"user\0");
    body.extend_from_slice(user.as_bytes());
    body.push(0);
    body.extend_from_slice(b"database\0");
    body.extend_from_slice(database.as_bytes());
    body.push(0);
    body.push(0);
    let len = i32::try_from(body.len() + 4).context("startup message too large")?;
    stream.write_all(&len.to_be_bytes())?;
    stream.write_all(&body)?;
    stream.flush()?;
    Ok(())
}

fn write_frontend_message(stream: &mut TcpStream, tag: u8, payload: &[u8]) -> Result<()> {
    let len = i32::try_from(payload.len() + 4).context("frontend message too large")?;
    stream.write_all(&[tag])?;
    stream.write_all(&len.to_be_bytes())?;
    stream.write_all(payload)?;
    Ok(())
}

fn read_backend_message(stream: &mut TcpStream) -> Result<(u8, Vec<u8>)> {
    let mut header = [0u8; 5];
    stream.read_exact(&mut header)?;
    let tag = header[0];
    let len = i32::from_be_bytes([header[1], header[2], header[3], header[4]]);
    ensure!(len >= 4, "invalid PostgreSQL message length {len}");
    let payload_len = usize::try_from(len - 4).context("negative payload length")?;
    let mut payload = vec![0u8; payload_len];
    stream.read_exact(&mut payload)?;
    Ok((tag, payload))
}

fn read_i32_be(buf: &[u8], offset: usize) -> Result<i32> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or_else(|| anyhow!("truncated PostgreSQL i32"))?;
    Ok(i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn parse_data_row(payload: &[u8]) -> Result<Vec<Option<String>>> {
    let count_slice = payload
        .get(0..2)
        .ok_or_else(|| anyhow!("truncated PostgreSQL DataRow"))?;
    let count = usize::from(u16::from_be_bytes([count_slice[0], count_slice[1]]));
    let mut cols = Vec::with_capacity(count);
    let mut pos = 2usize;
    for _ in 0..count {
        let len = read_i32_be(payload, pos)?;
        pos += 4;
        if len < 0 {
            cols.push(None);
        } else {
            let n = usize::try_from(len).context("negative column length")?;
            let bytes = payload
                .get(pos..pos + n)
                .ok_or_else(|| anyhow!("truncated PostgreSQL column bytes"))?;
            cols.push(Some(String::from_utf8_lossy(bytes).into_owned()));
            pos += n;
        }
    }
    Ok(cols)
}

fn parse_error_message(payload: &[u8]) -> String {
    let mut pos = 0;
    while let Some(&code) = payload.get(pos) {
        pos += 1;
        if code == 0 {
            break;
        }
        let end = payload
            .get(pos..)
            .and_then(|rest| rest.iter().position(|&b| b == 0))
            .map_or(payload.len(), |rel| pos + rel);
        if code == b'M' {
            return String::from_utf8_lossy(payload.get(pos..end).unwrap_or(&[])).into_owned();
        }
        pos = end.saturating_add(1);
    }
    "unknown error".to_owned()
}

/// Durable coordinator [`Store`] backed by PostgreSQL via [`PgExecutor`].
pub struct PostgresStore<E: PgExecutor> {
    exec: E,
    ended_cache: RefCell<BTreeMap<String, Arc<Job>>>,
    last_save_bytes: u64,
}

impl<E: PgExecutor> PostgresStore<E> {
    /// Wrap an executor and ensure the PostgreSQL coordinator schema exists.
    pub fn open(exec: E) -> Result<Self> {
        for ddl in POSTGRES_SCHEMA_SQL {
            exec.execute(ddl, &[])?;
        }
        Ok(Self {
            exec,
            ended_cache: RefCell::new(BTreeMap::new()),
            last_save_bytes: 0,
        })
    }
}

impl<E: PgExecutor> Store for PostgresStore<E> {
    fn load(&self) -> Result<Option<State>> {
        let rows = self
            .exec
            .query("SELECT json FROM wrq_state WHERE id = 1", &[])?;
        let Some(json) = rows
            .first()
            .and_then(|r| r.first())
            .and_then(Option::as_deref)
        else {
            return Ok(None);
        };
        let mut state: State = serde_json::from_str(json).context("decode wrq_state JSON")?;
        let ended_rows = self.exec.query(
            "SELECT id, json FROM wrq_ended_jobs ORDER BY ended_ms DESC, id DESC LIMIT $1",
            &[PgParam::Int(
                i64::try_from(MAX_IN_MEMORY_ENDED).unwrap_or(128),
            )],
        )?;
        let mut cache = self.ended_cache.borrow_mut();
        for row in ended_rows {
            if let (Some(Some(id)), Some(Some(job_json))) = (row.first(), row.get(1)) {
                let job: Job = serde_json::from_str(job_json)?;
                let arc = Arc::new(job);
                cache.insert(id.clone(), Arc::clone(&arc));
                state.jobs.entry(id.clone()).or_insert(arc);
            }
        }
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
        let sql = "SELECT json FROM wrq_ended_jobs WHERE id = $1";
        let params = [PgParam::Text(id.to_owned())];
        let rows = self.exec.query(sql, &params)?;
        let Some(json) = rows
            .first()
            .and_then(|r| r.first())
            .and_then(Option::as_deref)
        else {
            return Ok(current.cloned());
        };
        let job: Job = serde_json::from_str(json)?;
        let arc = Arc::new(job);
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
        let mut cache = self.ended_cache.borrow_mut();
        let mut persisted = state.clone();
        let mut to_upsert: Vec<(String, i64, Arc<Job>)> = Vec::new();
        let snapshot = state.jobs.snapshot();
        for (id, job) in &snapshot {
            if job.phase == Phase::Ended {
                if !cache.get(id).is_some_and(|saved| Arc::ptr_eq(saved, job)) {
                    let ended_ms =
                        i64::try_from(job.ended_ms.unwrap_or(job.submitted_ms)).unwrap_or(i64::MAX);
                    to_upsert.push((id.clone(), ended_ms, Arc::clone(job)));
                }
                persisted.jobs.remove(id);
            }
        }
        let state_json = serde_json::to_string(&persisted)?;
        self.last_save_bytes = u64::try_from(state_json.len()).unwrap_or(0);
        self.exec.execute("BEGIN", &[])?;
        let tx_result = (|| -> Result<()> {
            let upsert_job = "INSERT INTO wrq_ended_jobs (id, ended_ms, json) VALUES ($1, $2, $3) \
                ON CONFLICT (id) DO UPDATE SET ended_ms = EXCLUDED.ended_ms, json = EXCLUDED.json";
            for (id, ended_ms, job) in &to_upsert {
                let job_json = serde_json::to_string(job.as_ref())?;
                let params = [
                    PgParam::Text(id.clone()),
                    PgParam::Int(*ended_ms),
                    PgParam::Text(job_json),
                ];
                self.exec.execute(upsert_job, &params)?;
            }
            let upsert_state = "INSERT INTO wrq_state (id, json) VALUES (1, $1) \
                ON CONFLICT (id) DO UPDATE SET json = EXCLUDED.json";
            let state_params = [PgParam::Text(state_json)];
            self.exec.execute(upsert_state, &state_params)?;
            Ok(())
        })();
        if let Err(err) = tx_result {
            let _ = self.exec.execute("ROLLBACK", &[]);
            return Err(err);
        }
        self.exec.execute("COMMIT", &[])?;
        for (id, _, job) in to_upsert {
            cache.insert(id, job);
        }
        Ok(())
    }

    fn last_save_json_bytes(&self) -> u64 {
        self.last_save_bytes
    }

    fn append_level(
        &mut self,
        run: &str,
        sequence: u64,
        record: &LevelRecord,
        cap: usize,
    ) -> Result<()> {
        let seq_i64 = i64::try_from(sequence).unwrap_or(i64::MAX);
        let json = serde_json::to_string(record)?;
        self.exec.execute(
            "INSERT INTO wrq_level_series (run_id, sequence, json) VALUES ($1, $2, $3) \
             ON CONFLICT (run_id, sequence) DO NOTHING",
            &[
                PgParam::Text(run.to_owned()),
                PgParam::Int(seq_i64),
                PgParam::Text(json),
            ],
        )?;
        self.exec.execute(
            "INSERT INTO wrq_level_ack (run_id, last_sequence) VALUES ($1, $2) \
             ON CONFLICT (run_id) DO UPDATE SET last_sequence = CASE \
                 WHEN EXCLUDED.last_sequence > wrq_level_ack.last_sequence \
                 THEN EXCLUDED.last_sequence ELSE wrq_level_ack.last_sequence END",
            &[PgParam::Text(run.to_owned()), PgParam::Int(seq_i64)],
        )?;
        let cap_i64 = i64::try_from(cap.max(1)).unwrap_or(i64::MAX);
        self.exec.execute(
            "DELETE FROM wrq_level_series WHERE run_id = $1 AND sequence <= ( \
                 SELECT sequence FROM wrq_level_series WHERE run_id = $1 \
                 ORDER BY sequence DESC LIMIT 1 OFFSET $2 \
             )",
            &[PgParam::Text(run.to_owned()), PgParam::Int(cap_i64)],
        )?;
        Ok(())
    }

    fn levels(&self, run: &str) -> Result<Vec<(u64, LevelRecord)>> {
        let sql =
            "SELECT sequence, json FROM wrq_level_series WHERE run_id = $1 ORDER BY sequence ASC";
        let params = [PgParam::Text(run.to_owned())];
        let rows = self.exec.query(sql, &params)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if let (Some(Some(seq_s)), Some(Some(json))) = (row.first(), row.get(1)) {
                let seq: u64 = seq_s.parse().context("parse level sequence")?;
                let record: LevelRecord = serde_json::from_str(json)?;
                out.push((seq, record));
            }
        }
        Ok(out)
    }

    fn acknowledged(&self, run: &str) -> Result<u64> {
        let rows = self.exec.query(
            "SELECT last_sequence FROM wrq_level_ack WHERE run_id = $1",
            &[PgParam::Text(run.to_owned())],
        )?;
        let Some(seq_s) = rows
            .first()
            .and_then(|r| r.first())
            .and_then(Option::as_deref)
        else {
            return Ok(0);
        };
        seq_s.parse().context("parse last_sequence")
    }

    fn merge_levels(&mut self, run: &str, first: u64, second: u64) -> Result<()> {
        let second_i64 = i64::try_from(second).unwrap_or(i64::MAX);
        let first_i64 = i64::try_from(first).unwrap_or(i64::MAX);
        self.exec.execute(
            "DELETE FROM wrq_level_series WHERE run_id = $1 AND sequence = $2",
            &[PgParam::Text(run.to_owned()), PgParam::Int(first_i64)],
        )?;
        let _ = second_i64;
        Ok(())
    }

    fn record_run(&mut self, entry: &RunEntry, series: &[LevelRecord]) -> Result<()> {
        let key_json = serde_json::to_string(&entry.key)?;
        let entry_json = serde_json::to_string(entry)?;
        let series_json = serde_json::to_string(series)?;
        let ended_ms = i64::try_from(entry.ended_ms).unwrap_or(i64::MAX);
        self.exec.execute(
            "INSERT INTO wrq_tla_runs (run_id, config_key, ended_ms, entry_json, series_json) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (run_id) DO UPDATE SET \
                 config_key = EXCLUDED.config_key, \
                 ended_ms = EXCLUDED.ended_ms, \
                 entry_json = EXCLUDED.entry_json, \
                 series_json = EXCLUDED.series_json",
            &[
                PgParam::Text(entry.run.clone()),
                PgParam::Text(key_json),
                PgParam::Int(ended_ms),
                PgParam::Text(entry_json),
                PgParam::Text(series_json),
            ],
        )?;
        Ok(())
    }

    fn runs(&self, key: &RunKey) -> Result<Vec<RunEntry>> {
        let key_json = serde_json::to_string(key)?;
        let sql = "SELECT entry_json FROM wrq_tla_runs WHERE config_key = $1 ORDER BY ended_ms DESC, run_id DESC";
        let params = [PgParam::Text(key_json)];
        let rows = self.exec.query(sql, &params)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if let Some(Some(json)) = row.first() {
                out.push(serde_json::from_str(json)?);
            }
        }
        Ok(out)
    }

    fn run_series(&self, run: &str) -> Result<Option<Vec<LevelRecord>>> {
        let rows = self.exec.query(
            "SELECT series_json FROM wrq_tla_runs WHERE run_id = $1",
            &[PgParam::Text(run.to_owned())],
        )?;
        let Some(json) = rows
            .first()
            .and_then(|r| r.first())
            .and_then(Option::as_deref)
        else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_str(json)?))
    }

    fn history_use(&self) -> Result<HistoryUse> {
        let stored = self.stored_runs()?;
        let mut use_summary = HistoryUse {
            runs: 0,
            series: 0,
            bytes: 0,
        };
        for run in stored {
            use_summary.runs += 1;
            use_summary.bytes = use_summary
                .bytes
                .saturating_add(run.entry_bytes)
                .saturating_add(run.series_bytes.unwrap_or(0));
            if run.series_bytes.is_some() {
                use_summary.series += 1;
            }
        }
        Ok(use_summary)
    }

    fn stored_runs(&self) -> Result<Vec<StoredRun>> {
        let sql =
            "SELECT entry_json, series_json FROM wrq_tla_runs ORDER BY ended_ms DESC, run_id DESC";
        let rows = self.exec.query(sql, &[])?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if let (Some(Some(entry_json)), Some(series_opt)) = (row.first(), row.get(1)) {
                let entry: RunEntry = serde_json::from_str(entry_json)?;
                let entry_bytes = u64::try_from(entry_json.len()).unwrap_or(0);
                let series_bytes = series_opt
                    .as_deref()
                    .map(|s| u64::try_from(s.len()).unwrap_or(0));
                out.push(StoredRun {
                    entry,
                    entry_bytes,
                    series_bytes,
                });
            }
        }
        Ok(out)
    }

    fn drop_series(&mut self, runs: &[String]) -> Result<()> {
        let sql = "UPDATE wrq_tla_runs SET series_json = NULL WHERE run_id = $1";
        for run in runs {
            let params = [PgParam::Text(run.clone())];
            self.exec.execute(sql, &params)?;
        }
        Ok(())
    }

    fn drop_runs(&mut self, runs: &[String]) -> Result<()> {
        let sql = "DELETE FROM wrq_tla_runs WHERE run_id = $1";
        for run in runs {
            let params = [PgParam::Text(run.clone())];
            self.exec.execute(sql, &params)?;
        }
        Ok(())
    }

    fn forget_ended_cache(&self, id: &str) {
        self.ended_cache.borrow_mut().remove(id);
    }
}
