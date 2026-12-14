use crate::model::Source;
use crate::postgres_store::{PgExecutor, PgParam, PgWireClient, PostgresConfig, PostgresStore};
use crate::Store;
use anyhow::Result;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use wrq_runner::Phase;

/// In-memory SQLite adapter for [`PgExecutor`] that translates `$1..$N` placeholders to `?1..N`
/// so every PostgreSQL SQL statement in [`PostgresStore`] executes for real in unit tests.
struct SqlitePgAdapter(rusqlite::Connection);

impl SqlitePgAdapter {
    fn in_memory() -> Self {
        Self(rusqlite::Connection::open_in_memory().unwrap())
    }

    fn translate_sql(sql: &str) -> String {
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
                PgParam::Text(s) => rusqlite::types::Value::Text(s.clone()),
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

#[test]
fn postgres_store_implements_full_store_contract() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let base = crate::fixtures::basic(dir.path()).unwrap().state.jobs["job-1"].clone();

    let mut store = PostgresStore::open(SqlitePgAdapter::in_memory()).unwrap();
    assert!(store.load().unwrap().is_none());

    let mut state = crate::store_tests::state();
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

    let mut ended = active.clone();
    ended.id = "ended-1".into();
    ended.phase = Phase::Ended;
    ended.ended_ms = Some(2000);

    state.jobs.insert("active-1".into(), active);
    state.jobs.insert("ended-1".into(), ended);

    store.save(&state).unwrap();
    // Second save exercises already-cached ended job fast path.
    store.save(&state).unwrap();
    assert!(store.last_save_json_bytes() > 0);
    let snap = state.jobs.snapshot();
    let ended_arc = snap.get("ended-1").unwrap();
    assert!(store.durable_ended(ended_arc));

    let loaded = store.load().unwrap().expect("saved state");
    assert!(loaded.jobs.contains_key("active-1"));
    assert!(loaded.jobs.contains_key("ended-1"));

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

    // Level series + acknowledgment + merge.
    assert_eq!(store.acknowledged("run-1").unwrap(), 0);
    store
        .append_level("run-1", 1, &crate::store_tests::level(1), 2)
        .unwrap();
    store
        .append_level("run-1", 2, &crate::store_tests::level(2), 2)
        .unwrap();
    store
        .append_level("run-1", 3, &crate::store_tests::level(3), 2)
        .unwrap();
    assert_eq!(store.acknowledged("run-1").unwrap(), 3);
    assert_eq!(store.levels("run-1").unwrap().len(), 2);
    store.merge_levels("run-1", 2, 3).unwrap();
    assert_eq!(store.levels("run-1").unwrap().len(), 1);

    // TLA run history + retention helpers.
    let entry = crate::store_tests::run("run-1", "default", 5000);
    let key = entry.key.clone();
    store
        .record_run(&entry, &[crate::store_tests::level(1)])
        .unwrap();
    assert_eq!(store.runs(&key).unwrap().len(), 1);
    assert_eq!(store.run_series("run-1").unwrap().unwrap().len(), 1);
    let usage = store.history_use().unwrap();
    assert_eq!(usage.runs, 1);
    assert_eq!(usage.series, 1);
    assert!(usage.bytes > 0);
    assert_eq!(store.stored_runs().unwrap().len(), 1);

    store.drop_series(&["run-1".into()]).unwrap();
    assert!(store.run_series("run-1").unwrap().is_none());
    store.drop_runs(&["run-1".into()]).unwrap();
    assert!(store.runs(&key).unwrap().is_empty());
}
