use super::{RunnerEventLog, TelemetryPayloadV1};
use crate::runner_service::QuicRunnerOptions;
use rusqlite::{config::DbConfig, Connection};
use std::{path::Path, sync::atomic::AtomicBool};

// r[verify storage.event-replay]
#[test]
fn runner_event_log_reopens_ordered_lines_and_prunes_them_with_events() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("events.sqlite");
    let chunk = TelemetryPayloadV1::LogChunk {
        job_id: "job".into(),
        cursor: u64::MAX,
        lines: vec!["z".into(), "a\nb".into(), "z".into(), String::new()],
    };
    let empty_chunk = TelemetryPayloadV1::LogChunk {
        job_id: "job".into(),
        cursor: 0,
        lines: vec![],
    };
    let mut log = RunnerEventLog::open_with_cap(&path, 2).unwrap();
    assert_eq!(log.append(1, &chunk).unwrap(), 1);
    assert_eq!(log.append(2, &chunk).unwrap(), 2);
    drop(log);

    let mut log = RunnerEventLog::open_with_cap(&path, 2).unwrap();
    assert_eq!(log.append(3, &empty_chunk).unwrap(), 3);
    let replay = log.after(0, 10).unwrap();
    assert_eq!(replay[0].seq, 2);
    assert_eq!(replay[0].payload, chunk);
    assert_eq!(replay[1].payload, empty_chunk);
    let stored_line_count = || {
        Connection::open(&path)
            .unwrap()
            .query_row("SELECT count(*) FROM runner_event_log_lines", [], |row| {
                row.get::<_, u32>(0)
            })
            .unwrap()
    };
    assert_eq!(stored_line_count(), 4);
    assert_eq!(log.acknowledge(2).unwrap(), 1);
    assert_eq!(stored_line_count(), 0);
    assert_eq!(log.after(2, 1).unwrap()[0].seq, 3);
}

fn event_log_files(path: &Path) -> [Vec<u8>; 2] {
    [
        std::fs::read(path).unwrap(),
        std::fs::read(path.with_extension("sqlite-wal")).unwrap(),
    ]
}

fn write_legacy_event_log(path: &Path) -> [Vec<u8>; 2] {
    let old = Connection::open(path).unwrap();
    old.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .unwrap();
    old.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE runner_events(
             seq INTEGER PRIMARY KEY AUTOINCREMENT, ts_ms INTEGER NOT NULL, payload BLOB NOT NULL
         );
         INSERT INTO runner_events(ts_ms, payload) VALUES (42, x'01');",
    )
    .unwrap();
    drop(old);
    event_log_files(path)
}

#[test]
fn runner_event_log_refuses_legacy_schema_without_modifying_file() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("events.sqlite");
    let before = write_legacy_event_log(&path);
    let error = RunnerEventLog::open(&path).err().unwrap();
    assert!(error.to_string().contains("use a fresh database"));
    assert_eq!(event_log_files(&path), before);
}

fn managed_options() -> QuicRunnerOptions {
    QuicRunnerOptions {
        manager_addr: Some("127.0.0.1:1".parse().unwrap()),
        iroh: None,
        auth_token: String::new(),
        expected_cert_sha256: None,
        host_config: None,
        platform: String::new(),
        kinds: Vec::new(),
    }
}

#[test]
fn managed_runner_does_not_create_event_log_in_an_owned_directory() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let _lock = crate::service::lock_state(dir.path()).unwrap();
    let error = crate::serve_runner_with_quic(
        dir.path(),
        wrq_runner::RunnerConfig::default(),
        crate::ArchiveLimits::default(),
        Some(managed_options()),
        crate::ServiceShutdown::flag_only(&AtomicBool::new(true)),
    )
    .unwrap_err();
    assert!(error.to_string().contains("owns this state directory"));
    assert!(!dir.path().join("runner-events.sqlite").exists());
}

// r[verify storage.runner-preflight]
#[test]
fn runner_checks_both_stores_before_creating_event_log_or_socket() {
    for legacy in ["attempts.sqlite", "volume-reservations.sqlite"] {
        for quic in [None, Some(managed_options())] {
            let dir = tempfile::tempdir_in("../../tmp").unwrap();
            let attempts = dir.path().join("attempts");
            std::fs::create_dir(&attempts).unwrap();
            Connection::open(attempts.join(legacy))
                .unwrap()
                .execute_batch("CREATE TABLE legacy (ts_ms INTEGER)")
                .unwrap();
            let error = crate::serve_runner_with_quic(
                dir.path(),
                wrq_runner::RunnerConfig::default(),
                crate::ArchiveLimits::default(),
                quic,
                crate::ServiceShutdown::flag_only(&AtomicBool::new(true)),
            )
            .unwrap_err();
            assert!(format!("{error:#}").contains(legacy), "{error:#}");
            assert!(!dir.path().join("runner-events.sqlite").exists());
            assert!(!dir.path().join("runner.sock").exists());
        }
    }
}

// r[verify storage.runner-preflight]
#[test]
fn managed_runner_startup_reports_legacy_event_log_without_modifying_file() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("runner-events.sqlite");
    let before = write_legacy_event_log(&path);
    let error = crate::serve_runner_with_quic(
        dir.path(),
        wrq_runner::RunnerConfig::default(),
        crate::ArchiveLimits::default(),
        Some(managed_options()),
        crate::ServiceShutdown::flag_only(&AtomicBool::new(true)),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains(&*path.canonicalize().unwrap().to_string_lossy()),
        "{error}"
    );
    assert!(error.contains("use a fresh database"), "{error}");
    assert_eq!(event_log_files(&path), before);
}
