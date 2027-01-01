use crate::model::Source;
use crate::postgres_store::{PgExecutor, PgParam, PgWireClient, PostgresConfig, PostgresStore};
use crate::Store;
use anyhow::Result;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use wrq_runner::Phase;

/// SQLite adapter for store operations. The real search-path check runs in `e2e`.
struct SqlitePgAdapter(rusqlite::Connection);

impl SqlitePgAdapter {
    fn in_memory() -> Self {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        Self(db)
    }

    fn translate_sql(sql: &str) -> String {
        if sql == "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY" {
            return "BEGIN".into();
        }
        if sql.starts_with("SELECT c.relname FROM pg_catalog.pg_class") {
            return "SELECT tables.name FROM sqlite_schema AS tables JOIN pragma_table_info(tables.name) AS cols
                    WHERE tables.name IN ('wrq_state','wrq_level_seen') OR
                      (tables.name IN ('wrq_ended_jobs','wrq_level_series','wrq_tla_runs','wrq_level_ack') AND cols.name IN ('json','entry_json','series_json','run_id'))
                    LIMIT 1".into();
        }
        if sql.starts_with("SELECT pg_catalog.set_config('search_path'") {
            return "SELECT 'main'".into();
        }
        let sql = sql.strip_suffix(" FOR UPDATE").unwrap_or(sql);
        let mut out = String::with_capacity(sql.len());
        let bytes = sql.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'$' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                out.push('?');
            } else {
                out.push(bytes[i] as char);
            }
            i += 1;
        }
        out
    }

    fn bind(params: &[PgParam]) -> Vec<rusqlite::types::Value> {
        params
            .iter()
            .map(|p| match p {
                PgParam::Null => rusqlite::types::Value::Null,
                PgParam::Text(s) => {
                    assert!(!s.contains('\0'), "PostgreSQL rejects NUL in TEXT");
                    rusqlite::types::Value::Text(s.clone())
                }
                PgParam::Int(n) => rusqlite::types::Value::Integer(*n),
            })
            .collect()
    }
}

impl PgExecutor for SqlitePgAdapter {
    fn execute(&self, sql: &str, params: &[PgParam]) -> Result<u64> {
        let translated = Self::translate_sql(sql);
        let values = Self::bind(params);
        let count = self
            .0
            .execute(&translated, rusqlite::params_from_iter(values))?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    fn query(&self, sql: &str, params: &[PgParam]) -> Result<Vec<Vec<Option<String>>>> {
        let translated = Self::translate_sql(sql);
        let values = Self::bind(params);
        let mut stmt = self.0.prepare(&translated)?;
        let col_count = stmt.column_count();
        let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let mut cols = Vec::with_capacity(col_count);
            for idx in 0..col_count {
                let val = row.get_ref(idx)?;
                let cell = match val {
                    rusqlite::types::ValueRef::Null => None,
                    rusqlite::types::ValueRef::Integer(n) => Some(n.to_string()),
                    rusqlite::types::ValueRef::Real(f) => Some(f.to_string()),
                    rusqlite::types::ValueRef::Text(t) => {
                        Some(String::from_utf8_lossy(t).into_owned())
                    }
                    rusqlite::types::ValueRef::Blob(b) => {
                        Some(String::from_utf8_lossy(b).into_owned())
                    }
                };
                cols.push(cell);
            }
            out.push(cols);
        }
        Ok(out)
    }
}

fn send_backend(stream: &mut impl Write, tag: u8, payload: &[u8]) {
    let len = i32::try_from(payload.len() + 4).unwrap();
    stream.write_all(&[tag]).unwrap();
    stream.write_all(&len.to_be_bytes()).unwrap();
    stream.write_all(payload).unwrap();
    stream.flush().unwrap();
}

fn read_frontend(stream: &mut impl Read) -> (u8, Vec<u8>) {
    let mut hdr = [0u8; 5];
    stream.read_exact(&mut hdr).unwrap();
    let len = usize::try_from(i32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) - 4).unwrap();
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).unwrap();
    (hdr[0], payload)
}

#[test]
fn postgres_config_parses_urls_and_rejects_invalid() {
    let cfg = PostgresConfig::parse_url("postgres://wrq:pw@db.local:5433/wrq_prod").unwrap();
    assert_eq!(cfg.host, "db.local");
    assert_eq!(cfg.port, 5433);
    assert_eq!(cfg.user, "wrq");
    assert_eq!(cfg.password.as_deref(), Some("pw"));
    assert_eq!(cfg.database, "wrq_prod");

    let defaults = PostgresConfig::parse_url("postgresql://localhost/wrq").unwrap();
    assert_eq!(defaults.port, 5432);
    assert_eq!(defaults.user, "wrq");
    assert!(defaults.password.is_none());

    assert!(PostgresConfig::parse_url("http://localhost/wrq").is_err());
    assert!(PostgresConfig::parse_url("postgres://localhost/").is_err());
    let _ = PostgresConfig::from_env();
    assert!(PostgresConfig::from_env_with(|_| None).unwrap().is_none());
    assert!(
        PostgresConfig::from_env_with(|k| (k == "WRQ_POSTGRES_URL").then(|| "  ".into()))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        PostgresConfig::from_env_with(|k| {
            (k == "WRQ_POSTGRES_URL").then(|| "postgres://wrq@localhost/wrq".into())
        })
        .unwrap()
        .unwrap()
        .database,
        "wrq"
    );
}

#[test]
fn pg_wire_client_completes_v3_handshake_queries_and_errors() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        // Read startup packet.
        let mut len_buf = [0u8; 4];
        sock.read_exact(&mut len_buf).unwrap();
        let len = usize::try_from(i32::from_be_bytes(len_buf) - 4).unwrap();
        let mut startup = vec![0u8; len];
        sock.read_exact(&mut startup).unwrap();

        // Request cleartext password (3), read 'p', send AuthOk (0), ParamStatus, ReadyForQuery.
        send_backend(&mut sock, b'R', &3i32.to_be_bytes());
        let (pw_tag, pw_payload) = read_frontend(&mut sock);
        assert_eq!(pw_tag, b'p');
        assert_eq!(pw_payload, b"secret\0");
        send_backend(&mut sock, b'R', &0i32.to_be_bytes());
        send_backend(&mut sock, b'S', b"server_version\016.0\0");
        send_backend(&mut sock, b'Z', b"I");

        // Exchange 1: query returning 1 DataRow with [Some("ok"), None].
        for expected in [b'P', b'B', b'E', b'S'] {
            let (tag, _) = read_frontend(&mut sock);
            assert_eq!(tag, expected);
        }
        send_backend(&mut sock, b'1', &[]);
        send_backend(&mut sock, b'2', &[]);
        let mut data_row = Vec::new();
        data_row.extend_from_slice(&2u16.to_be_bytes());
        data_row.extend_from_slice(&2i32.to_be_bytes());
        data_row.extend_from_slice(b"ok");
        data_row.extend_from_slice(&(-1i32).to_be_bytes());
        send_backend(&mut sock, b'D', &data_row);
        send_backend(&mut sock, b'C', b"SELECT 1\0");
        send_backend(&mut sock, b'Z', b"I");

        // Exchange 2: succeeding execute.
        for expected in [b'P', b'B', b'E', b'S'] {
            let (tag, _) = read_frontend(&mut sock);
            assert_eq!(tag, expected);
        }
        send_backend(&mut sock, b'1', &[]);
        send_backend(&mut sock, b'2', &[]);
        send_backend(&mut sock, b'C', b"UPDATE 1\0");
        send_backend(&mut sock, b'Z', b"I");

        // Exchange 3: ErrorResponse.
        for expected in [b'P', b'B', b'E', b'S'] {
            let (tag, _) = read_frontend(&mut sock);
            assert_eq!(tag, expected);
        }
        send_backend(&mut sock, b'E', b"SERROR\0Mpermission denied\0\0");
        send_backend(&mut sock, b'Z', b"I");

        // Second connection: startup ErrorResponse without 'M' field.
        let (mut sock2, _) = listener.accept().unwrap();
        let mut len_buf2 = [0u8; 4];
        sock2.read_exact(&mut len_buf2).unwrap();
        let len2 = usize::try_from(i32::from_be_bytes(len_buf2) - 4).unwrap();
        let mut startup2 = vec![0u8; len2];
        sock2.read_exact(&mut startup2).unwrap();
        send_backend(&mut sock2, b'E', b"SERROR\0\0");
    });

    let cfg = PostgresConfig {
        host: "127.0.0.1".into(),
        port: addr.port(),
        user: "wrq".into(),
        password: Some("secret".into()),
        database: "wrq".into(),
    };
    let client = PgWireClient::connect(&cfg).unwrap();

    let rows = client
        .query(
            "SELECT $1, $2, $3",
            &[
                PgParam::Text("hello".into()),
                PgParam::Int(42),
                PgParam::Null,
            ],
        )
        .unwrap();
    assert_eq!(rows, vec![vec![Some("ok".to_owned()), None]]);

    assert_eq!(client.execute("UPDATE t SET x = 1", &[]).unwrap(), 0);

    let err = client.execute("DROP TABLE forbidden", &[]).unwrap_err();
    assert!(err.to_string().contains("permission denied"));

    assert!(PgWireClient::connect(&cfg).is_err());

    server.join().unwrap();
}

// r[verify storage.relational-ledger]
#[test]
fn postgres_store_implements_full_store_contract() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let base = crate::fixtures::basic(dir.path()).unwrap().state.jobs["job-1"].clone();

    let mut store = PostgresStore::open(SqlitePgAdapter::in_memory()).unwrap();
    assert!(store.load().unwrap().is_none());

    let mut state = crate::store_tests::state();
    state.set_queue_hold(Some(wrq_core::QueueHold {
        since: wrq_core::UnixMillis::from_millis(1000),
        reason: "deploy\0in progress".into(),
    }));
    let mut active = base.clone();
    active.id = "active-1".into();
    active.source = Source {
        project: "wrq".into(),
        worktree: "/tmp/wt".into(),
        agent: None,
        branch: None,
        repository: None,
        owner: Some("sergey".into()),
    };
    active.name = "gate".into();
    active.phase = Phase::Running;
    active.submitted_ms = 1000;
    active.args = (0..130).map(|index| format!("argument-{index}")).collect();
    active
        .args
        .extend(["\0".to_owned(), "~wrq:AA==".to_owned()]);

    let mut ended = active.clone();
    ended.id = "ended-1".into();
    ended.phase = Phase::Ended;
    ended.ended_ms = Some(u64::MAX);

    state.jobs.insert("active-1".into(), active);
    state.jobs.insert("ended-1".into(), ended);

    store.save(&state).unwrap();
    assert!(store.last_save_bytes() > 0);
    store.save(&state).unwrap();
    assert_eq!(store.last_save_bytes(), 0);
    let snap = state.jobs.snapshot();
    let ended_arc = snap.get("ended-1").unwrap();
    assert!(store.durable_ended(ended_arc));

    let loaded = store.load().unwrap().expect("saved state");
    assert_eq!(loaded.queue_hold(), state.queue_hold());
    assert_eq!(loaded.jobs["ended-1"].ended_ms, Some(u64::MAX));
    assert_eq!(loaded.jobs["active-1"].args, state.jobs["active-1"].args);
    assert_eq!(loaded.jobs["ended-1"].args, state.jobs["ended-1"].args);
    assert!(loaded.jobs["active-1"].placement_lease.is_none());

    // Cache hit, cache eviction + DB fallback, missing id, and active job via job_by_id.
    assert_eq!(
        store.job_by_id("ended-1", None).unwrap().unwrap().id,
        "ended-1"
    );
    store.forget_ended_cache("ended-1");
    assert!(!store.durable_ended(ended_arc));
    let fetched = store.job_by_id("ended-1", None).unwrap().unwrap();
    assert_eq!(fetched.id, "ended-1");
    assert!(store.job_by_id("no-such-job", None).unwrap().is_none());
    let active_arc = Arc::new(loaded.jobs.get("active-1").unwrap().clone());
    assert_eq!(
        store
            .job_by_id("active-1", Some(&active_arc))
            .unwrap()
            .unwrap()
            .id,
        "active-1"
    );
}

#[cfg(unix)]
fn failed_late_job_encoding_is_atomic(store: &mut impl Store) {
    use std::os::unix::ffi::OsStringExt as _;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut state = crate::fixtures::basic(dir.path()).unwrap().state;
    let first = state.jobs.get_mut("job-1").unwrap();
    first.phase = Phase::Running;
    first.name = "original".into();
    store.save(&state).unwrap();

    state.jobs.get_mut("job-1").unwrap().name = "changed".into();
    let mut last = state.jobs["job-1"].clone();
    last.id = "job-2".into();
    last.phase = Phase::Ended;
    last.ended_ms = Some(42);
    last.tree = std::ffi::OsString::from_vec(vec![0xff]).into();
    state.jobs.insert(last.id.clone(), last);
    assert!(store.save(&state).is_err());
    let saved = store.load().unwrap().unwrap();
    assert_eq!(saved.jobs["job-1"].name, "original");
    assert!(saved.jobs.get("job-2").is_none());

    // load() can refresh the save caches. Fail again and retry without an intervening read.
    assert!(store.save(&state).is_err());
    state.jobs.get_mut("job-2").unwrap().tree = dir.path().into();
    store.save(&state).unwrap();
    let saved = store.load().unwrap().unwrap();
    assert_eq!(saved.jobs["job-1"].name, "changed");
    assert_eq!(saved.jobs["job-2"].ended_ms, Some(42));
}

#[cfg(unix)]
#[test]
fn late_job_encoding_error_rolls_back_both_stores_before_retry() {
    failed_late_job_encoding_is_atomic(
        &mut crate::SqliteStore::open(std::path::Path::new(":memory:")).unwrap(),
    );
    failed_late_job_encoding_is_atomic(
        &mut PostgresStore::open(SqlitePgAdapter::in_memory()).unwrap(),
    );
}

fn typed_history_round_trip(store: &mut impl Store) {
    use crate::store_tests::{level, run};
    use wrq_runner::{Counts, LevelResources, Outcome, Pause, PauseKind};

    let mut entry = run("run-1", "default\0", u64::MAX);
    entry.spec_hash = Some("spec".into());
    entry.config_hash = Some("config".into());
    entry.size = Some(wrq_core::Size::Big);
    entry.source.project = "source — different from the run key".into();
    entry.source.agent = Some(String::new());
    entry.source.branch = Some("~wrq:AA==".into());
    entry.source.repository = Some("repo".into());
    entry.source.owner = Some("owner".into());
    entry.started_ms = 9;
    entry.running_ms = u64::MAX - 1;
    entry.paused_ms = u64::MAX - 2;
    entry.peak_memory = u64::MAX - 3;
    entry.peak_disk = u64::MAX - 4;
    entry.written_bytes = Some(0);
    entry.counts = Counts {
        depth: 3,
        generated: u64::MAX - 5,
        distinct: 8,
        queue: 2,
    };
    entry.outcome = Outcome::Paused(Pause::new(PauseKind::ResumeFailed, "checkpoint\0prêt"));
    entry.complete = false;

    let mut older = level(1);
    older.counts = entry.counts;
    older.kind = "first".into();
    older.resources = LevelResources {
        memory_current: Some(u64::MAX),
        memory_peak: None,
        engine_rss: Some(0),
        engine_accounted: Some(3),
        disk_bytes: u64::MAX - 1,
        disk_incomplete: true,
    };
    let mut later = level(2);
    later.level_baseline = older.counts;
    later.running_ms = u64::MAX;
    later.resolution_ms = u64::MAX - 1;
    later.wall_ms = u64::MAX - 2;
    later.resumes = 3;
    later.coarse = true;
    later.counts_known = false;
    let last = level(3);

    // Merging keeps the later sample's facts and aggregates the range. Replaying a
    // merged-away sequence is still a duplicate, even if the series has spare room.
    assert_eq!(store.acknowledged(&entry.run).unwrap(), 0);
    store
        .append_level(&entry.run, &entry.run, 1, &older, 2)
        .unwrap();
    store
        .append_level(&entry.run, &entry.run, 2, &later, 2)
        .unwrap();
    assert_eq!(
        store.levels(&entry.run).unwrap(),
        [(1, older.clone()), (2, later.clone())]
    );
    store
        .append_level(&entry.run, &entry.run, 3, &last, 2)
        .unwrap();
    let mut merged = later.clone();
    merged.from_depth = older.from_depth;
    merged.size += older.size;
    merged.resumes += older.resumes;
    merged.merged = true;
    assert_eq!(
        store.levels(&entry.run).unwrap(),
        [(2, merged.clone()), (3, last.clone())]
    );
    store
        .append_level(&entry.run, &entry.run, 1, &last, 3)
        .unwrap();
    assert_eq!(
        store.levels(&entry.run).unwrap(),
        [(2, merged.clone()), (3, last.clone())]
    );
    assert!(store.merge_levels(&entry.run, 1, 3).is_err());
    assert!(store.merge_levels(&entry.run, 3, 4).is_err());
    store.merge_levels(&entry.run, 2, 3).unwrap();
    let mut merged_last = last;
    merged_last.from_depth = merged.from_depth;
    merged_last.size += merged.size;
    merged_last.resumes += merged.resumes;
    merged_last.merged = true;
    assert_eq!(store.levels(&entry.run).unwrap(), [(3, merged_last)]);
    assert_eq!(store.acknowledged(&entry.run).unwrap(), 3);

    let second = run("run-2", "default\0", 5000);
    assert_eq!(store.run_series(&entry.run).unwrap(), None);
    store.record_run(&second, &[]).unwrap();
    // Not depth order: retained by input ordinal, including across insert batches.
    let series: Vec<_> = [later, older]
        .into_iter()
        .chain((3..=130).map(level))
        .collect();
    store.record_run(&entry, &series).unwrap();
    assert_eq!(
        store.runs(&entry.key).unwrap(),
        [entry.clone(), second.clone()]
    );
    assert_eq!(store.run_series(&entry.run).unwrap(), Some(series));
    assert_eq!(store.run_series(&second.run).unwrap(), Some(Vec::new()));

    entry.outcome = Outcome::Failed(i32::MIN);
    store.record_run(&entry, &[]).unwrap();
    assert_eq!(store.run_series(&entry.run).unwrap(), Some(Vec::new()));
    assert_eq!(
        store.runs(&entry.key).unwrap(),
        [entry.clone(), second.clone()]
    );
    let usage = store.history_use().unwrap();
    assert_eq!((usage.runs, usage.series), (2, 2));
    let stored = store.stored_runs().unwrap();
    assert_eq!(
        usage.bytes,
        stored
            .iter()
            .map(|r| r.entry_bytes + r.series_bytes.unwrap())
            .sum::<u64>()
    );

    store.drop_series(std::slice::from_ref(&entry.run)).unwrap();
    assert_eq!(store.run_series(&entry.run).unwrap(), None);
    assert_eq!(
        store.runs(&entry.key).unwrap(),
        [entry.clone(), second.clone()]
    );
    store.drop_runs(&[entry.run, second.run.clone()]).unwrap();
    assert_eq!(store.run_series(&second.run).unwrap(), None);
    assert!(store.runs(&entry.key).unwrap().is_empty());
    assert_eq!(store.history_use().unwrap().bytes, 0);
}

// r[verify storage.run-history]
#[test]
fn postgres_typed_history_round_trip() {
    let exec = SqlitePgAdapter::in_memory();
    exec.0.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    let mut store = PostgresStore::open(exec).unwrap();
    typed_history_round_trip(&mut store);
}

#[test]
fn postgres_failed_active_removal_preserves_index_and_job_until_retry() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("ledger.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    let mut store = PostgresStore::open(SqlitePgAdapter(db)).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    let mut state = crate::fixtures::basic(dir.path()).unwrap().state;
    state.jobs.get_mut("job-1").unwrap().phase = Phase::Running;
    store.save(&state).unwrap();
    let job = state.jobs.remove("job-1").unwrap();
    for table in ["wrq_active_jobs", "ledger_job"] {
        db.execute_batch(&format!(
            "CREATE TRIGGER refuse_delete BEFORE DELETE ON {table}
             BEGIN SELECT RAISE(ABORT,'blocked removal'); END;"
        ))
        .unwrap();
        assert!(store.save(&state).is_err());
        db.execute_batch("DROP TRIGGER refuse_delete").unwrap();
        let loaded = store.load().unwrap().unwrap();
        assert_eq!(loaded.jobs["job-1"].name, job.name);
    }
    store.save(&state).unwrap();
    assert!(store.load().unwrap().unwrap().jobs.get("job-1").is_none());
}

#[test]
fn postgres_failed_series_replacement_preserves_entry_and_original_levels() {
    use crate::store_tests::{level, run};

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("history.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    let mut store = PostgresStore::open(SqlitePgAdapter(db)).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    let original = run("r", "default", 100);
    let replacement = run("r", "default", 200);
    store.record_run(&original, &[level(1)]).unwrap();
    for operation in [
        "INSERT ON wrq_tla_runs",
        "DELETE ON wrq_tla_series",
        "INSERT ON wrq_tla_series",
        "INSERT ON wrq_tla_series_levels",
    ] {
        db.execute_batch(&format!(
            "CREATE TRIGGER refuse_write BEFORE {operation}
             BEGIN SELECT RAISE(ABORT,'blocked replacement'); END;"
        ))
        .unwrap();
        assert!(store.record_run(&replacement, &[level(2)]).is_err());
        db.execute_batch("DROP TRIGGER refuse_write").unwrap();
        assert_eq!(store.runs(&original.key).unwrap(), [original.clone()]);
        assert_eq!(store.run_series("r").unwrap(), Some(vec![level(1)]));
    }
}

#[test]
fn postgres_preserves_registration_modes_across_reopen() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("postgres.sqlite");
    crate::store_tests::registration_roundtrip(|| {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        PostgresStore::open(SqlitePgAdapter(db)).unwrap()
    });
}

#[test]
fn postgres_refuses_the_previous_job_layout_without_adding_columns() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("postgres.sqlite");
    let open = || PostgresStore::open(SqlitePgAdapter(rusqlite::Connection::open(&path).unwrap()));
    drop(open().unwrap());
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("ALTER TABLE ledger_job DROP COLUMN value__github_ci__kvm")
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    let error = open().err().unwrap();
    assert!(error.to_string().contains("use a fresh database"));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn postgres_refuses_a_legacy_ledger() {
    let exec = SqlitePgAdapter::in_memory();
    exec.0
        .execute_batch("CREATE TABLE wrq_state (id INTEGER PRIMARY KEY, json TEXT)")
        .unwrap();
    let error = PostgresStore::open(exec).err().unwrap();
    assert!(error.to_string().contains("use a fresh database"));
}

#[path = "postgres_store_e2e_tests.rs"]
mod e2e;

// r[verify storage.fact-recovery]
#[test]
fn postgres_keeps_level_receipts_until_settlement_commits() {
    crate::history_tests::receipts_until_commit(
        |path| {
            let db = rusqlite::Connection::open(path).unwrap();
            db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
            PostgresStore::open(SqlitePgAdapter(db)).unwrap()
        },
        "wrq_ended_jobs",
    );
}

// r[verify storage.fact-replay]
#[test]
fn postgres_deduplicates_compacted_facts_and_cleans_up_evicted_runs() {
    let exec = SqlitePgAdapter::in_memory();
    let mut store = PostgresStore::open(exec).unwrap();
    let entry = crate::store_tests::run("r", "default", 100);
    let mut sample = crate::store_tests::level(1);
    sample.size = 10;
    store.record_run(&entry, &[]).unwrap();
    for sequence in [3, 5, 7, 2, 4, 3, 2] {
        store.append_level("r", "r", sequence, &sample, 2).unwrap();
    }
    store.append_level("r", "r-1", 1, &sample, 2).unwrap();
    store.append_level("r-2", "r-2", 1, &sample, 2).unwrap();
    let levels = store.levels("r").unwrap();
    assert_eq!(
        levels
            .iter()
            .map(|(seq, record)| (*seq, record.size))
            .collect::<Vec<_>>(),
        [(5, 40), (7, 10)]
    );
    assert_eq!(store.acknowledged("r").unwrap(), 7);
    store.drop_runs(&["r".to_owned()]).unwrap();
    assert!(store.levels("r").unwrap().is_empty());
    assert_eq!(store.acknowledged("r").unwrap(), 0);
    assert!(store.levels("r-1").unwrap().is_empty());
    assert_eq!(store.acknowledged("r-1").unwrap(), 0);
    assert_eq!(store.acknowledged("r-2").unwrap(), 1);
}

// r[verify storage.run-history]
#[test]
fn sqlite_typed_history_round_trip() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut store = crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    typed_history_round_trip(&mut store);
}
