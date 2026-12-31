use crate::{Job, SqliteStore, Trigger, VersionBuild, VersionBuildQueue, VersionBuilder};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};
use wrq_runner::{Outcome, Phase};

fn request(digit: char, at: u64) -> VersionBuild {
    let commit: String = std::iter::repeat_n(digit, 40).collect();
    VersionBuild::new(
        "https://forge.invalid/wrq",
        "main",
        &commit,
        &format!(
            "0.1.0-{}-{}",
            &commit[..7],
            wrq_core::format_utc_stamp(1_796_000_000 + at)
        ),
        Trigger::Api,
    )
    .unwrap()
}

struct FakeBuilder {
    job: Job,
    starts: usize,
}

impl VersionBuilder for FakeBuilder {
    fn ensure_job(&mut self, id: &str, _: &VersionBuild) -> anyhow::Result<Job> {
        if self.job.id != id {
            self.job.id = id.into();
            self.starts += 1;
        }
        Ok(self.job.clone())
    }
}

fn candidate(root: &Path, id: &str, version: &str) {
    let dir = root.join(format!("candidate-{id}"));
    fs::create_dir_all(dir.join("ui")).unwrap();
    fs::write(dir.join("ui/index.html"), "example").unwrap();
    fs::write(dir.join("wrq"), "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(dir.join("wrq"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        dir.join("manifest.toml"),
        format!("version = {version:?}\nprotocol = 5\nledger_schema = 4\n"),
    )
    .unwrap();
}

#[test]
fn version_build_request_does_not_read_slots_during_promotion() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = root.join("state.sqlite");
    let writer = SqliteStore::open(&db).unwrap();
    let reader = SqliteStore::open(&db).unwrap();
    reader
        .version_build_db()
        .busy_timeout(std::time::Duration::ZERO)
        .unwrap();
    let queue = VersionBuildQueue::new(&reader, root);
    let first = queue.request(request('a', 10)).unwrap();
    let pending = queue.request(request('b', 11)).unwrap();
    let tx = rusqlite::Transaction::new_unchecked(
        writer.version_build_db(),
        rusqlite::TransactionBehavior::Immediate,
    )
    .unwrap();
    tx.execute_batch(
        "DELETE FROM runner_version_build_slots WHERE slot = 'active';
         UPDATE runner_version_build_slots SET slot = 'active' WHERE slot = 'pending';",
    )
    .unwrap();
    assert!(queue.request(request('a', 10)).is_err());
    tx.commit().unwrap();
    assert_eq!(queue.request(request('b', 12)).unwrap(), pending);
    assert_ne!(queue.request(request('a', 13)).unwrap(), first);
}

#[test]
fn version_build_coalesces_durably() {
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let root = temp.path();
    let path = root.join("state.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let queue = VersionBuildQueue::new(&store, root);
    let first_request = request('a', 10);
    let version = first_request.version().to_owned();
    assert_eq!(
        first_request.args(),
        [
            "https://forge.invalid/wrq",
            "main",
            &"a".repeat(40),
            &version
        ]
    );
    let first = queue.request(first_request).unwrap();
    let (mut job, _) = crate::runner_service_tests::submitted(root);
    job.phase = Phase::Running;
    let mut builder = FakeBuilder { job, starts: 0 };
    queue.reconcile(&mut builder).unwrap();
    assert_eq!(queue.request(request('a', 11)).unwrap(), first);
    let displaced = queue.request(request('b', 12)).unwrap();
    let latest = queue.request(request('c', 13)).unwrap();
    assert_ne!(latest, displaced);
    assert_eq!(queue.request(request('c', 14)).unwrap(), latest);
    queue.reconcile(&mut builder).unwrap();
    assert_eq!(builder.starts, 1);
    candidate(root, &first, &version);
    candidate(root, &displaced, &version);
    drop(store);
    let store = SqliteStore::open(&path).unwrap();
    let queue = VersionBuildQueue::new(&store, root);
    queue.reconcile(&mut builder).unwrap();
    assert!(!root.join(format!("candidate-{displaced}")).exists());
    assert!(root.join(format!("candidate-{first}")).is_dir());
    assert_eq!(builder.starts, 1);
    builder.job.phase = Phase::Ended;
    builder.job.outcome = Some(Outcome::Passed);
    queue.reconcile(&mut builder).unwrap();
    assert_eq!(queue.request(request('a', 15)).unwrap(), first);
    assert!(root
        .join("versions")
        .join(&version)
        .join("failed")
        .is_file());
    assert_eq!(
        store
            .runner_version(&version)
            .unwrap()
            .unwrap()
            .build_outcome,
        Some(Outcome::Passed)
    );
    queue.reconcile(&mut builder).unwrap();
    assert_eq!(builder.job.id, latest);
    assert_eq!(builder.starts, 2);
    assert!(matches!(
        store
            .runner_version(request('c', 13).version())
            .unwrap()
            .unwrap()
            .build_outcome,
        Some(Outcome::Error(_))
    ));
    queue.reconcile(&mut builder).unwrap();
    assert_eq!(builder.starts, 2);
}

#[test]
fn version_build_refuses_an_unreadable_inventory_and_ignores_non_utf8_names() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let root = temp.path();
    let store = SqliteStore::open(":memory:".as_ref()).unwrap();
    let queue = VersionBuildQueue::new(&store, root);
    fs::write(root.join("versions"), "not a directory").unwrap();
    assert!(queue.request(request('a', 10)).is_err());
    fs::remove_file(root.join("versions")).unwrap();
    fs::create_dir_all(
        root.join("versions")
            .join(OsStr::from_bytes(b"version-\xff")),
    )
    .unwrap();
    queue.request(request('a', 10)).unwrap();
}

#[test]
fn version_build_can_retry_an_unsaved_request() {
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let store = SqliteStore::open(":memory:".as_ref()).unwrap();
    let db = store.version_build_db();
    db.execute_batch("CREATE TRIGGER reject_queue BEFORE INSERT ON runner_version_queue BEGIN SELECT RAISE(ABORT, 'queue write rejected'); END;").unwrap();
    let queue = VersionBuildQueue::new(&store, temp.path());
    assert!(queue
        .request(request('a', 10))
        .unwrap_err()
        .to_string()
        .contains("queue write rejected"));
    db.execute_batch("DROP TRIGGER reject_queue").unwrap();
    let first = queue.request(request('a', 11)).unwrap();
    assert_eq!(queue.request(request('a', 12)).unwrap(), first);
}

#[test]
fn version_build_replays_an_occupied_target_without_blocking_pending() {
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let root = temp.path();
    let db = root.join("state.sqlite");
    let first = request('a', 10);
    let version = first.version().to_owned();
    let store = SqliteStore::open(&db).unwrap();
    let queue = VersionBuildQueue::new(&store, root);
    let first_id = queue.request(first).unwrap();
    let next_id = queue.request(request('b', 11)).unwrap();
    let (mut job, _) = crate::runner_service_tests::submitted(root);
    job.phase = Phase::Ended;
    job.outcome = Some(Outcome::Passed);
    let mut builder = FakeBuilder { job, starts: 0 };
    let occupied = root.join("versions").join(&version);
    fs::create_dir_all(&occupied).unwrap();
    fs::write(occupied.join("wrq"), "operator binary").unwrap();
    store
        .record_runner_version(&crate::VersionRecord {
            version: version.clone(),
            job_id: Some("operator".into()),
            ..Default::default()
        })
        .unwrap();
    drop(store);
    let store = SqliteStore::open(&db).unwrap();
    VersionBuildQueue::new(&store, root)
        .reconcile(&mut builder)
        .unwrap();
    assert_eq!(
        fs::read_to_string(occupied.join("wrq")).unwrap(),
        "operator binary"
    );
    assert_eq!(
        store
            .runner_version(&version)
            .unwrap()
            .unwrap()
            .job_id
            .as_deref(),
        Some("operator")
    );
    drop(store);
    let store = SqliteStore::open(&db).unwrap();
    let queue = VersionBuildQueue::new(&store, root);
    assert!(queue
        .publication_conflict(&first_id)
        .unwrap()
        .unwrap()
        .contains("different build"));
    queue.reconcile(&mut builder).unwrap();
    assert_eq!(builder.job.id, next_id);
}

#[test]
fn version_build_does_not_reuse_an_incomplete_published_directory() {
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let root = temp.path();
    let store = SqliteStore::open(":memory:".as_ref()).unwrap();
    let queue = VersionBuildQueue::new(&store, root);
    let incomplete = request('a', 10);
    let path = root.join("versions").join(incomplete.version());
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("wrq"), "not executable").unwrap();
    fs::write(path.join("manifest.toml"), "invalid manifest").unwrap();
    assert!(!crate::version_history::complete_version(&path, incomplete.version()).unwrap());
    fs::set_permissions(path.join("wrq"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!crate::version_history::complete_version(&path, incomplete.version()).unwrap());
    fs::create_dir(path.join("ui")).unwrap();
    fs::write(path.join("ui/index.html"), "example").unwrap();
    assert!(!crate::version_history::complete_version(&path, incomplete.version()).unwrap());
    std::os::unix::fs::symlink("storage", root.join("storage")).unwrap();
    let error = crate::version_history::complete_version(
        &root.join("storage").join(incomplete.version()),
        incomplete.version(),
    )
    .unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<std::io::Error>()
            .unwrap()
            .raw_os_error(),
        Some(libc::ELOOP)
    );
    let manifest = path.join("manifest.toml");
    fs::remove_file(&manifest).unwrap();
    fs::create_dir(&manifest).unwrap();
    assert!(!crate::version_history::complete_version(&path, incomplete.version()).unwrap());
    fs::remove_dir(&manifest).unwrap();
    fs::write(
        &manifest,
        format!(
            "version = {:?}\nprotocol = 5\nledger_schema = 4\n",
            incomplete.version()
        ),
    )
    .unwrap();
    let ui = path.join("ui");
    fs::remove_dir_all(&ui).unwrap();
    std::os::unix::fs::symlink("ui", &ui).unwrap();
    let build = request('a', 11);
    let version = build.version().to_owned();
    let expected = queue.request(build).unwrap();
    let pending = queue.request(request('b', 12)).unwrap();
    let (job, _) = crate::runner_service_tests::submitted(root);
    let mut builder = FakeBuilder { job, starts: 0 };
    queue.reconcile(&mut builder).unwrap();
    assert_eq!(builder.starts, 1);
    assert_eq!(builder.job.id, expected);

    candidate(root, &expected, &version);
    let ui = root.join(format!("candidate-{expected}/ui"));
    fs::remove_dir_all(&ui).unwrap();
    std::os::unix::fs::symlink("ui", &ui).unwrap();
    builder.job.phase = Phase::Ended;
    builder.job.outcome = Some(Outcome::Passed);
    queue.reconcile(&mut builder).unwrap();
    let record = store.runner_version(&version).unwrap().unwrap();
    assert!(matches!(record.build_outcome, Some(Outcome::Error(_))));
    assert!(record.build_failure.unwrap().contains("incomplete"));
    assert!(!root.join("versions").join(version).exists());
    queue.reconcile(&mut builder).unwrap();
    assert_eq!(builder.job.id, pending);
}

#[test]
fn version_build_retries_publication_io_before_advancing() {
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let root = temp.path();
    let store = SqliteStore::open(":memory:".as_ref()).unwrap();
    let queue = VersionBuildQueue::new(&store, root);
    let first = request('a', 10);
    let version = first.version().to_owned();
    let id = queue.request(first).unwrap();
    candidate(root, &id, &version);
    let next = queue.request(request('b', 11)).unwrap();
    let versions = root.join("versions");
    fs::write(&versions, "temporarily blocked").unwrap();
    let (mut job, _) = crate::runner_service_tests::submitted(root);
    job.phase = Phase::Ended;
    job.outcome = Some(Outcome::Passed);
    let mut builder = FakeBuilder { job, starts: 0 };
    assert!(queue.reconcile(&mut builder).is_err());
    assert!(queue.publication_conflict(&id).unwrap().is_none());
    assert_eq!(builder.job.id, id);
    fs::remove_file(&versions).unwrap();
    queue.reconcile(&mut builder).unwrap();
    assert!(versions.join(version).join("failed").is_file());
    queue.reconcile(&mut builder).unwrap();
    assert_eq!(builder.job.id, next);
}

#[test]
fn version_build_validates_request_identity() {
    let commit = "a".repeat(40);
    let version = format!("1.0.0-{}-20261216T000001Z", &commit[..7]);
    for (url, commit, version) in [
        ("not a url", commit.as_str(), version.as_str()),
        (
            "https://person:secret@forge.invalid/wrq",
            commit.as_str(),
            version.as_str(),
        ),
        ("https://forge.invalid/wrq", "xyz", version.as_str()),
        ("https://forge.invalid/wrq", commit.as_str(), "../escape"),
    ] {
        assert!(VersionBuild::new(url, "main", commit, version, Trigger::Api).is_err());
    }
}
