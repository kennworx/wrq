use super::{prepare, Working};
use rusqlite::Connection;
use std::{fs, path::Path, sync::atomic::AtomicBool};

#[test]
fn free_bytes_widens_statvfs_fields_before_multiplying() {
    assert_eq!(super::free_bytes(u32::MAX, 4096_u64), 17_592_186_040_320);
    assert_eq!(super::free_bytes(1_u64 << 40, 4096_u32), 1_u64 << 52);
    assert_eq!(super::free_bytes(u64::MAX, 4096_u64), u64::MAX);
}

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Self {
        let fixture = Self(tempfile::tempdir_in("../../tmp").unwrap());
        let db = Connection::open(fixture.original()).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE jobs(id); INSERT INTO jobs VALUES (42); CREATE TABLE pages(data); INSERT INTO pages VALUES (zeroblob(1200000)); PRAGMA user_version=3").unwrap();
        fixture
    }

    fn root(&self) -> &Path {
        self.0.path()
    }

    fn original(&self) -> std::path::PathBuf {
        self.root().join("state.sqlite")
    }

    fn prepare(&self) -> Working {
        prepare(
            self.root(),
            "2.0.0",
            (3, 4),
            &AtomicBool::new(false),
            super::available,
            |_, _| Ok(()),
        )
        .unwrap()
    }

    fn expect(&self, schema: u32, rows: &str) {
        let db = Connection::open(self.original()).unwrap();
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
    }
}

fn leave_wal(path: &Path, sql: &str) {
    assert!(std::process::Command::new("python3").args(["-c", "import os, sqlite3, sys; db = sqlite3.connect(sys.argv[1]); db.execute('PRAGMA journal_mode=WAL'); db.executescript(sys.argv[2]); os._exit(0)"])
        .arg(path).arg(sql).status().unwrap().success());
    assert!(path.with_extension("sqlite-wal").exists());
}

fn migrate(work: &Working) {
    leave_wal(
        &work.path(),
        "INSERT INTO jobs VALUES (99); PRAGMA user_version=4;",
    );
}

#[test]
fn isolated_space_refuses_before_creating_copies() {
    let fixture = Fixture::new();
    let error = prepare(
        fixture.root(),
        "2.0.0",
        (3, 4),
        &AtomicBool::new(false),
        |_| Ok(1),
        |_, _| panic!("copy started"),
    );
    let Err(error) = error else {
        panic!("accepted one byte");
    };
    let reason = format!("{error:#}");
    assert!(
        reason.contains("required") && reason.contains("available 1 bytes"),
        "{reason}"
    );
    assert!(!fixture.root().join("backup-pre-schema-1").exists());
}

#[test]
fn isolated_copies_report_increasing_page_counts_and_discard_on_drop() {
    let fixture = Fixture::new();
    let mut steps = Vec::new();
    let work = prepare(
        fixture.root(),
        "2.0.0",
        (3, 4),
        &AtomicBool::new(false),
        super::available,
        |step, count| {
            steps.push((step, count));
            Ok(())
        },
    )
    .unwrap();
    for step in ["pre-schema backup", "working ledger copy"] {
        let counts: Vec<_> = steps
            .iter()
            .filter_map(|(name, count)| (*name == step).then_some(*count))
            .collect();
        assert_eq!(counts.first(), Some(&0));
        assert!(counts.len() > 3 && counts.windows(2).all(|pair| pair.first() < pair.last()));
    }
    let path = work.path();
    migrate(&work);
    drop(work);
    assert!(!path.exists());
    fixture.expect(3, "42");
    assert!(fixture
        .root()
        .join("backup-pre-schema-1/state.sqlite")
        .exists());
}

#[test]
fn isolated_cancel_immediately_before_rename_preserves_original() {
    let fixture = Fixture::new();
    leave_wal(&fixture.original(), "INSERT INTO jobs VALUES (43);");
    let mut work = fixture.prepare();
    migrate(&work);
    let path = work.path();
    let error = work
        .publish(|| anyhow::bail!("startup deadline"))
        .unwrap_err();
    assert!(format!("{error:#}").contains("startup deadline"));
    assert!(!work.published());
    drop(work);
    assert!(!path.exists());
    fixture.expect(3, "42,43");
}

// r[verify storage.schema-backup]
#[test]
fn isolated_rename_commits_wal_and_restart_cleanup_cannot_revert_it() {
    let fixture = Fixture::new();
    leave_wal(&fixture.original(), "INSERT INTO jobs VALUES (43);");
    let mut work = fixture.prepare();
    migrate(&work);
    let path = work.path();
    work.publish(|| {
        let Err(error) = super::lock_path(fixture.root()) else {
            panic!("path lock was released before rename");
        };
        assert!(format!("{error:#}").contains("another launcher owns schema publication"));
        Ok(())
    })
    .unwrap();
    assert!(work.published());
    assert!(work
        .publish(|| panic!("published twice"))
        .unwrap_err()
        .to_string()
        .contains("already published"));
    drop(work);
    assert!(!path.exists());
    for suffix in ["sqlite-wal", "sqlite-shm", "sqlite-journal"] {
        assert!(!fixture.original().with_extension(suffix).exists());
    }
    let stage = fixture.root().join(".schema-work-leftover");
    fs::create_dir(&stage).unwrap();
    fs::write(stage.join(super::OWNER), "2.0.0").unwrap();
    let _lock = super::reclaim(fixture.root()).unwrap();
    assert!(!stage.exists());
    fixture.expect(4, "42,43,99");
    let backup = Connection::open(fixture.root().join("backup-pre-schema-1/state.sqlite")).unwrap();
    assert_eq!(
        backup
            .query_row("SELECT group_concat(id) FROM jobs", [], |row| row
                .get::<_, String>(0))
            .unwrap(),
        "42,43"
    );
}

// r[verify storage.schema-publication]
#[test]
fn isolated_external_commit_and_path_replacement_survive_refusal() {
    for replaced in [false, true] {
        let fixture = Fixture::new();
        let mut work = fixture.prepare();
        migrate(&work);
        if replaced {
            fs::rename(fixture.original(), fixture.root().join("old.sqlite")).unwrap();
        }
        let db = Connection::open(fixture.original()).unwrap();
        db.execute_batch("CREATE TABLE IF NOT EXISTS jobs(id); INSERT INTO jobs VALUES (71); PRAGMA user_version=3;").unwrap();
        drop(db);
        let error = work.publish(|| Ok(())).unwrap_err();
        let expected = if replaced {
            "identity changed"
        } else {
            "outside commit"
        };
        assert!(format!("{error:#}").contains(expected));
        fixture.expect(3, if replaced { "71" } else { "42,71" });
    }
}

#[test]
fn isolated_original_writer_is_not_displaced_and_can_commit() {
    let fixture = Fixture::new();
    let mut work = fixture.prepare();
    migrate(&work);
    let writer = Connection::open(fixture.original()).unwrap();
    writer
        .execute_batch("BEGIN IMMEDIATE; INSERT INTO jobs VALUES (71)")
        .unwrap();
    let error = work.publish(|| Ok(())).unwrap_err();
    assert!(format!("{error:#}").contains("locked"));
    writer.execute_batch("COMMIT").unwrap();
    fixture.expect(3, "42,71");
}

#[test]
fn isolated_rejects_non_regular_original_and_unusable_sidecar_paths() {
    let fixture = Fixture::new();
    let path = fixture.original();
    let journal = path.with_extension("sqlite-journal");
    super::remove_empty_journal(&path).unwrap();
    fs::write(&journal, "sidecar").unwrap();
    assert!(super::standalone(&path)
        .unwrap_err()
        .to_string()
        .contains("sidecar still present"));
    super::remove_empty_journal(&path).unwrap_err();
    assert!(journal.exists());
    super::standalone(&path.join("not-a-directory")).unwrap_err();
    super::remove_empty_journal(&path.join("not-a-directory")).unwrap_err();
    super::available(&path.join("not-a-directory")).unwrap_err();
    let symlink = fixture.root().join("linked.sqlite");
    std::os::unix::fs::symlink(&path, &symlink).unwrap();
    assert!(super::identity_of(&symlink)
        .unwrap_err()
        .to_string()
        .contains("not a regular file"));
}

#[test]
fn isolated_refuses_path_replacement_at_the_final_lock_check() {
    let fixture = Fixture::new();
    let mut work = fixture.prepare();
    migrate(&work);
    let original = fixture.original();
    let replacement = fixture.root().join("outside.sqlite");
    let db = Connection::open(&replacement).unwrap();
    db.execute_batch("CREATE TABLE jobs(id); INSERT INTO jobs VALUES (71); PRAGMA user_version=3")
        .unwrap();
    drop(db);
    let error = work
        .publish(|| {
            fs::rename(&replacement, &original)?;
            Ok(())
        })
        .unwrap_err();
    assert!(format!("{error:#}").contains("identity changed"));
    fixture.expect(3, "71");
}

#[test]
fn isolated_commit_at_wal_conversion_boundary_survives() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};
    let fixture = Fixture::new();
    leave_wal(&fixture.original(), "INSERT INTO jobs VALUES (43);");
    let mut work = fixture.prepare();
    migrate(&work);
    let path = fixture.original();
    let injected = std::sync::Arc::new(AtomicBool::new(false));
    let seen = injected.clone();
    work.observer
        .as_ref()
        .unwrap()
        .authorizer(Some(move |context: AuthContext<'_>| {
            let boundary = matches!(
                context.action,
                AuthAction::Transaction {
                    operation: TransactionOperation::Begin
                } | AuthAction::Pragma {
                    pragma_name: "journal_mode",
                    pragma_value: Some("DELETE")
                }
            );
            if boundary && !seen.swap(true, std::sync::atomic::Ordering::Relaxed) {
                leave_wal(&path, "INSERT INTO jobs VALUES (71);");
            }
            Authorization::Allow
        }))
        .unwrap();
    let error = work.publish(|| Ok(())).unwrap_err();
    assert!(injected.load(std::sync::atomic::Ordering::Relaxed));
    assert!(format!("{error:#}").contains("outside commit"));
    drop(work);
    fixture.expect(3, "42,43,71");
}

#[test]
fn isolated_keeps_writers_out_during_original_journal_conversion() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    let fixture = Fixture::new();
    leave_wal(&fixture.original(), "INSERT INTO jobs VALUES (43);");
    let mut work = fixture.prepare();
    migrate(&work);
    let path = fixture.original();
    let probed = std::sync::Arc::new(AtomicBool::new(false));
    let seen = probed.clone();
    work.observer.as_ref().unwrap().authorizer(Some(move |context: AuthContext<'_>| {
        if matches!(context.action, AuthAction::Pragma { pragma_name: "journal_mode", pragma_value: Some("TRUNCATE") }) {
            let status = std::process::Command::new("python3").args(["-c", "import sqlite3, sys\ndb = sqlite3.connect(sys.argv[1], timeout=0)\ntry:\n db.execute('INSERT INTO jobs VALUES (71)')\n db.commit()\nexcept sqlite3.OperationalError as error:\n sys.exit(0 if 'locked' in str(error) else 2)\nsys.exit(1)"]).arg(&path).status().unwrap();
            assert!(status.success(), "outside writer was not locked: {status}");
            seen.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        Authorization::Allow
    })).unwrap();
    work.publish(|| Ok(())).unwrap();
    assert!(probed.load(std::sync::atomic::Ordering::Relaxed));
    fixture.expect(4, "42,43,99");
}

#[test]
fn isolated_stop_during_working_copy_keeps_completed_backup() {
    use std::sync::atomic::Ordering;
    let fixture = Fixture::new();
    let stop = AtomicBool::new(false);
    let result = prepare(
        fixture.root(),
        "2.0.0",
        (3, 4),
        &stop,
        super::available,
        |step, count| {
            if step == "working ledger copy" && count > 0 {
                stop.store(true, Ordering::Relaxed);
            }
            Ok(())
        },
    );
    let Err(error) = result else {
        panic!("prepared despite stop in working copy");
    };
    assert!(format!("{error:#}").contains("stopped"));
    assert!(fixture
        .root()
        .join("backup-pre-schema-1/state.sqlite")
        .is_file());
    assert!(fs::read_dir(fixture.root()).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(super::PREFIX)));
    fixture.expect(3, "42");
}

// r[verify storage.schema-publication]
#[test]
fn isolated_wrong_schema_is_refused_without_touching_original() {
    let fixture = Fixture::new();
    let error = fixture.prepare().publish(|| Ok(())).unwrap_err();
    assert!(format!("{error:#}").contains("did not reach schema 4"));
    fixture.expect(3, "42");
}
