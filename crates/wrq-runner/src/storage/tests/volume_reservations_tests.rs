use super::*;
use crate::engine::container_engine::ContainerEngine as _;
use crate::{MockEngine, Runner, RunnerConfig};

fn job_evidence(job: &str) -> VolumeOwnerEvidence {
    VolumeOwnerEvidence {
        labels: Some(BTreeMap::from([("wrq.job".into(), job.into())])),
        ..Default::default()
    }
}

// r[verify jobs.volume-reuse]
#[test]
fn runner_restores_volume_reservations_before_claim_or_attachment() {
    const HELD: &str = "private-cache-name";
    const FREE: &str = "unrelated-cache-name";
    let engine = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().join("attempts");
    let open = || Runner::open(root.clone(), RunnerConfig::default()).unwrap();
    drop(open());
    assert!(!root.join(FILE).exists(), "old state needs no store");
    let store = VolumeReservations::open(&root).unwrap();
    for name in [HELD, "wrq-blocked"] {
        store
            .reserve(name, &VolumeOwnerEvidence::default(), 0)
            .unwrap()
            .unwrap();
    }
    drop(store);
    let runner = open();
    let error = runner.default_network("blocked").unwrap_err();
    assert!(error
        .to_string()
        .contains("waiting for a volume removal to settle"));
    assert!(
        engine.calls().is_empty(),
        "refused before taking a project name"
    );

    for name in [HELD, FREE] {
        engine
            .create_volume(
                name,
                &std::collections::BTreeMap::new(),
                std::time::Duration::from_secs(1),
            )
            .unwrap();
    }
    let tree = dir.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    std::fs::write(
        tree.join("compose.yml"),
        "services:
  job:
    image: alpine
    command: ['sleep', '300']
    volumes: ['cache:/data']
volumes:
  cache:
    external: true
    name: ${CACHE_NAME}
",
    )
    .unwrap();
    let start = |id, name| {
        let job = wrq_core::JobFile::parse(&format!(
            "[jobs.sample]
kind='container'
cpus=1
memory='32MiB'
timeout='1m'
compose='compose.yml'
service='job'
[jobs.sample.env]
CACHE_NAME='{name}'
"
        ))
        .unwrap();
        runner
            .start(crate::RunRequest {
                id,
                tree: &tree,
                job: job.job("sample").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "test",
                owner: None,
                tests_pool: None,
            })
            .unwrap()
    };
    let held = start("held", HELD);
    let Some(crate::Outcome::Error(message)) = held.outcome else {
        panic!("expected refusal for the reserved external name");
    };
    assert!(
        message.contains("waiting for a volume removal to settle"),
        "{message}"
    );
    assert!(!message.contains(HELD));
    assert!(!engine
        .calls()
        .iter()
        .any(|call| call.starts_with("compose ")
            && call.split_whitespace().any(|word| word == "create")));

    let free = start("free", FREE);
    assert_eq!(free.phase, crate::Phase::Running);
    assert!(runner.cancel(&free.id).unwrap().cleaned);
}

#[test]
fn runner_refuses_to_open_unreadable_volume_reservations() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let file = root.path().join(FILE);
    for contents in [b"not a database".as_slice(), b"".as_slice()] {
        std::fs::write(&file, contents).unwrap();
        let result = Runner::open(root.path().into(), RunnerConfig::default());
        let Err(error) = result else {
            panic!("an existing, unreadable or schemaless store must not be treated as absent");
        };
        assert!(error.to_string().contains(FILE), "{error}");
        assert_eq!(std::fs::read(&file).unwrap(), contents);
    }
}

#[test]
fn volume_reservations_reopen_with_exact_evidence() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let name = "project-scratch";
    let evidence = VolumeOwnerEvidence {
        labels: Some(BTreeMap::from([
            ("wrq.runner".into(), "instance".into()),
            ("wrq.job".into(), "job".into()),
            ("wrq.created".into(), "1000".into()),
        ])),
        created_at: Some("2026-12-09T19:24:52Z".into()),
        options: Some(BTreeMap::from([(
            "device".into(),
            "/scratch/project/job".into(),
        )])),
    };
    let store = VolumeReservations::open(root.path()).unwrap();
    assert!(store.get(name).unwrap().is_none(), "pre-reservation state");
    let reservation = store.reserve(name, &evidence, 1234).unwrap().unwrap();
    drop(store);

    let store = VolumeReservations::open(root.path()).unwrap();
    let restored = store.get(name).unwrap().unwrap();
    assert_eq!(restored.name, name);
    assert_eq!(restored.owner_evidence, evidence);
    assert_eq!(restored.reserved_ms, 1234);
    assert_eq!(restored.generation, reservation.generation);
}

// r[verify jobs.volume-generation]
#[test]
fn volume_reservations_reject_duplicate_mismatched_and_stale_writes() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let store = VolumeReservations::open(root.path()).unwrap();
    let owner = job_evidence("old-job");
    let first = store.reserve("claim", &owner, 100).unwrap().unwrap();
    let other = store.reserve("other", &owner, 100).unwrap().unwrap();
    let peer = VolumeReservations::open(root.path()).unwrap();
    assert!(peer
        .reserve("claim", &job_evidence("new-job"), 200)
        .unwrap()
        .is_none());
    let retained = peer.get("claim").unwrap().unwrap();
    assert_eq!(retained.owner_evidence, owner);
    assert_eq!(retained.reserved_ms, 100);
    assert_eq!(retained.generation, first.generation);

    let mut mismatch = peer.get("claim").unwrap().unwrap();
    mismatch.name = "other".into();
    assert!(!peer.release(&mismatch).unwrap());
    assert_eq!(
        peer.get("other").unwrap().unwrap().generation,
        other.generation
    );
    assert!(peer.release(&retained).unwrap());
    assert!(store.get("claim").unwrap().is_none());
    assert!(store.release(&other).unwrap());
    drop(peer);
    drop(store);

    // Reuse the exact same name, evidence and time after the store has emptied and reopened.
    let store = VolumeReservations::open(root.path()).unwrap();
    let replacement = store.reserve("claim", &owner, 100).unwrap().unwrap();
    assert!(!store.release(&first).unwrap());
    assert_eq!(
        store.get("claim").unwrap().unwrap().generation,
        replacement.generation
    );
    assert!(store.release(&replacement).unwrap());
    assert!(store.get("claim").unwrap().is_none());
}

// r[verify storage.volume-commit]
#[test]
fn volume_reservations_failed_writes_do_not_publish_or_forget_reservations() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let store = VolumeReservations::open(root.path()).unwrap();
    let owner = job_evidence("job");
    let held = store.reserve("held", &owner, 100).unwrap().unwrap();
    let db = Connection::open(root.path().join(FILE)).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_reserve BEFORE INSERT ON volume_reservation_evidence BEGIN
             SELECT RAISE(ABORT, 'reservation write failed');
         END;
         CREATE TRIGGER fail_release BEFORE DELETE ON volume_reservations BEGIN
             SELECT RAISE(ABORT, 'reservation release failed');
         END;",
    )
    .unwrap();
    assert!(matches!(
        store.reserve("new", &owner, 200),
        Err(crate::Error::Sqlite(_))
    ));
    assert!(matches!(store.release(&held), Err(crate::Error::Sqlite(_))));
    drop(store);
    let store = VolumeReservations::open(root.path()).unwrap();
    assert!(store.get("new").unwrap().is_none());
    let restored = store.get("held").unwrap().unwrap();
    assert_eq!(restored.generation, held.generation);
    assert_eq!(restored.owner_evidence, owner);
    assert_eq!(restored.reserved_ms, 100);
}

#[test]
fn volume_reservations_unreadable_state_is_not_an_empty_store() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(root.path().join(FILE), b"not a database").unwrap();
    assert!(matches!(
        VolumeReservations::open(root.path()),
        Err(crate::Error::Sqlite(_))
    ));
}

// r[verify storage.runner-preflight]
#[test]
fn volume_reservations_reject_legacy_json_without_mutating_it() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join(FILE);
    let wal = root.path().join(format!("{FILE}-wal"));
    {
        let db = Connection::open(&path).unwrap();
        db.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )
        .unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE volume_reservations (
                 generation INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE,
                 owner_evidence TEXT NOT NULL, reserved_ms INTEGER NOT NULL
             );
             INSERT INTO volume_reservations (name, owner_evidence, reserved_ms)
             VALUES ('private-cache', '{}', 100);",
        )
        .unwrap();
    }
    let before = std::fs::read(&path).unwrap();
    let before_wal = std::fs::read(&wal).unwrap();
    let open_error = VolumeReservations::open(root.path()).err().unwrap();
    let restore_error = VolumeReservations::restore_names(root.path()).unwrap_err();
    for error in [open_error, restore_error] {
        assert!(
            error
                .to_string()
                .contains("use a fresh volume reservation database"),
            "{error}"
        );
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(std::fs::read(wal).unwrap(), before_wal);
}
