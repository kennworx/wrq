use super::select;
use rusqlite::Connection;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc};

fn candidate(root: &Path, version: &str, schema: u32, script: &str) {
    let dir = root.join("versions").join(version);
    fs::create_dir_all(dir.join("web")).unwrap();
    fs::write(dir.join("web/index.html"), "fixture").unwrap();
    fs::write(
        dir.join("manifest.toml"),
        format!(
            "version = '{version}'\nprotocol = {}\nledger_schema = {schema}\n",
            wrq_core::PROTOCOL_VERSION
        ),
    )
    .unwrap();
    let binary = dir.join("wrq");
    fs::write(&binary, script).unwrap();
    fs::set_permissions(binary, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn isolated_refuses_uncooperative_raise_before_starting_it() {
    refuse_raise("false", "does not advertise cooperative handover");
    refuse_raise("true", "does not advertise working-ledger support");
}

fn refuse_raise(handover: &str, expected: &str) {
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let root = temp.path();
    let db = Connection::open(root.join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE jobs(id); INSERT INTO jobs VALUES (42); PRAGMA user_version=3")
        .unwrap();
    candidate(
        root,
        "2.0.0",
        4,
        r#"#!/bin/sh
if [ "$1" = version ]; then
    printf '%s\n' '{"protocol":6,"ledger_schema":4,"handover":HANDOVER}'
    exit 0
fi
touch "$1/started"
exit 44
"#
        .replace("HANDOVER", handover)
        .as_str(),
    );
    candidate(root, "1.0.0", 3, FALLBACK);
    assert_eq!(
        select(root, &[root.into()], &Arc::default()).unwrap(),
        Some(17)
    );
    assert!(!root.join("started").exists());
    assert!(!root.join("backup-pre-schema-1").exists());
    let reason = fs::read_to_string(root.join("versions/2.0.0/failed")).unwrap();
    assert!(reason.contains("stopped-runner backup"), "{reason}");
    assert!(reason.contains(expected), "{reason}");
}

#[test]
fn incomplete_facts_probe_does_not_block_fallback() {
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let root = temp.path();
    let db = Connection::open(root.join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE jobs(id); PRAGMA user_version=3")
        .unwrap();
    drop(db);
    candidate(
        root,
        "2.0.0",
        4,
        r#"#!/bin/sh
printf '%s' '{"protocol":6,"ledger_schema":4,'
exit 0
"#,
    );
    candidate(root, "1.0.0", 3, FALLBACK);
    assert_eq!(
        select(root, &[root.into()], &Arc::default()).unwrap(),
        Some(17)
    );
    let reason = fs::read_to_string(root.join("versions/2.0.0/failed")).unwrap();
    assert!(
        reason.contains("does not report its protocol and ledger schema"),
        "{reason}"
    );
    assert!(!root.join("backup-pre-schema-1").exists());
}

const FALLBACK: &str = concat!(
    "#!/bin/sh\n",
    include_str!("../../../tests/launcher/reports.sh"),
    "\nexport WRQ_ROOT=\"$1\"\nready\nexit 17\n"
);

const COOPERATIVE: &str = r"#!/usr/bin/env python3
import json, os, sqlite3, sys, time
from pathlib import Path
if sys.argv[1] == 'version':
    print(json.dumps(dict(protocol=6, ledger_schema=4, handover=True, working_ledger=True)))
    sys.exit(0)
root, mode = Path(sys.argv[1]), sys.argv[2]
original = root / 'state.sqlite'
work = os.environ.get('WRQ_WORKING_LEDGER')
def report(step, count=None, **overrides):
    fields = dict(pid=os.getpid(), token=os.environ['WRQ_STARTUP_TOKEN'], handover_id=None,
                  version=os.environ['WRQ_VERSION'], step=step, count=count)
    fields.update(overrides)
    temporary = root / 'fake-startup.tmp'
    db = sqlite3.connect(temporary)
    db.execute('CREATE TABLE startup(id INTEGER PRIMARY KEY, pid INTEGER, token TEXT, handover_id TEXT, version TEXT, step TEXT, completed INTEGER, since_ms INTEGER, image_recording TEXT)')
    db.execute('INSERT INTO startup VALUES(1,:pid,:token,:handover_id,:version,:step,:count,0,NULL)', fields)
    db.commit()
    db.close()
    temporary.rename(root / 'startup.sqlite')
assert work is not None
pid = os.fork()
if pid == 0:
    db = sqlite3.connect(work)
    db.execute('PRAGMA journal_mode=WAL')
    db.executescript('INSERT INTO jobs VALUES (99); PRAGMA user_version=4;')
    os._exit(0)  # Leave the committed WAL for the launcher to fold in.
assert os.waitpid(pid, 0)[1] == 0
assert Path(work + '-wal').exists()
reader = sqlite3.connect(original)
assert reader.execute('PRAGMA user_version').fetchone() == (3,)
reader.close()
if mode == 'early':
    sys.exit(23)
if mode == 'stale':
    report('ledger ready for publication', token='stale')
    time.sleep(0.1)
    report('ledger ready for publication', handover_id='previous-exec')
    time.sleep(0.1)
    report('service up')
    time.sleep(8)
if mode == 'progress':
    for count in range(6):
        report('migration', count)
        time.sleep(.25)
if mode == 'outside':
    db = sqlite3.connect(original)
    db.execute('INSERT INTO jobs VALUES (71)')
    db.commit()
    db.close()
if mode == 'writer':
    db = sqlite3.connect(original)
    db.execute('BEGIN IMMEDIATE')
    db.execute('INSERT INTO jobs VALUES (71)')
if mode == 'held':
    db = sqlite3.connect(work)
    db.execute('PRAGMA journal_mode=WAL')
    db.execute('BEGIN')
    db.execute('SELECT id FROM jobs').fetchall()
if mode == 'identity':
    original.rename(root / 'old.sqlite')
    db = sqlite3.connect(original)
    db.executescript('CREATE TABLE jobs(id); INSERT INTO jobs VALUES (71); PRAGMA user_version=3;')
    db.close()
report('ledger ready for publication')
while not Path(work).with_name('published').exists():
    time.sleep(.01)
assert not Path(work).exists()
with sqlite3.connect(original) as db:
    assert db.execute('PRAGMA user_version').fetchone() == (4,)
if mode == 'postcommit':
    time.sleep(8)
report('service up')
sys.exit(41)
";

fn exercise(mode: &str, schema: u32, rows: &str, failure: Option<&str>) {
    std::env::set_var("WRQ_READY_STALL_SECS", "1");
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let root = temp.path().canonicalize().unwrap();
    let path = root.join("state.sqlite");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE jobs(id); INSERT INTO jobs VALUES (42); PRAGMA user_version=3;").unwrap();
    drop(db);
    if mode != "identity" {
        // Leave committed WAL at the original path as well.
        assert!(std::process::Command::new("python3").args(["-c", "import os, sqlite3, sys; db=sqlite3.connect(sys.argv[1]); db.execute('INSERT INTO jobs VALUES (43)'); db.commit(); os._exit(0)"]).arg(&path).status().unwrap().success());
    }
    candidate(&root, "2.0.0", 4, COOPERATIVE);
    candidate(
        &root,
        "1.0.0",
        3,
        &FALLBACK.replace("exit 17", "touch \"$1/predecessor-started\"; exit 17"),
    );
    let abandoned = root.join(".schema-work-leftover");
    fs::create_dir(&abandoned).unwrap();
    fs::write(abandoned.join(".wrq-schema-work-v1"), "abandoned").unwrap();
    let args = [root.clone().into_os_string(), mode.into()];
    if mode == "postcommit" {
        candidate(&root, "0.9.0", 4, FALLBACK);
    }
    let mut exit = select(&root, &args, &Arc::default()).unwrap();
    if mode == "postcommit" {
        assert_eq!(exit, None);
        let reason = fs::read_to_string(root.join("versions/2.0.0/failed")).unwrap();
        assert!(reason.contains("published ledger retained"), "{reason}");
        exit = select(&root, &args, &Arc::default()).unwrap();
        assert_eq!(wrq_manager::Startup::read(&root).unwrap().version, "0.9.0");
        assert!(!root.join("predecessor-started").exists());
    }
    let marker = root.join("versions/2.0.0/failed");
    if let Some(failure) = failure {
        let reason = fs::read_to_string(marker).unwrap();
        assert!(reason.contains(failure), "{reason}");
        assert_eq!(exit, Some(17));
    } else {
        assert!(!marker.exists());
        assert_eq!(exit, Some(41));
        assert!(!root.join("state.sqlite-wal").exists());
        assert!(!root.join("state.sqlite-shm").exists());
    }
    assert!(!abandoned.exists());
    assert!(fs::read_dir(&root).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".schema-work-")));
    let db = Connection::open(path).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
            .unwrap(),
        schema
    );
    assert_eq!(
        db.query_row("SELECT group_concat(id) FROM jobs", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        rows
    );
    assert!(root.join("backup-pre-schema-1/state.sqlite").is_file());
}

#[test]
fn isolated_progress_and_wal_publication() {
    exercise("progress", 4, "42,43,99", None);
}

// r[verify storage.schema-rollback]
#[test]
fn isolated_timeout_after_rename_reselects_against_the_published_ledger() {
    exercise("postcommit", 4, "42,43,99", Some("no startup progress"));
}

// r[verify storage.schema-publication]
#[test]
fn isolated_early_exit_preserves_original_jobs() {
    exercise("early", 3, "42,43", Some("status 23"));
}

// r[verify storage.schema-publication]
#[test]
fn isolated_stale_reports_and_service_up_do_not_authorize_rename() {
    exercise("stale", 3, "42,43", Some("no startup progress"));
}

#[test]
fn isolated_outside_commit_preserved() {
    exercise("outside", 3, "42,43,71", Some("outside commit"));
}

#[test]
fn isolated_active_writer_refuses_publication() {
    exercise("writer", 3, "42,43", Some("publication refused"));
}

#[test]
fn isolated_open_working_handle_refuses_publication() {
    exercise("held", 3, "42,43", Some("publication refused"));
}

#[test]
fn isolated_replaced_original_refuses_publication() {
    exercise("identity", 3, "71", Some("identity changed"));
}
