use crate::build_retention::prune_with;
use std::{cell::RefCell, fs, path::Path};

fn builds(root: &Path, names: &[&str]) {
    for name in names {
        let dir = root.join("versions").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("wrq"), "binary").unwrap();
        fs::write(dir.join("manifest.toml"), format!("version = '{name}'\n")).unwrap();
    }
}

fn prune(root: &Path, running: &str, launcher: Option<&str>, keep: usize) -> String {
    let mut log = Vec::new();
    prune_with(root, running, launcher, keep, &mut log, |path| {
        fs::remove_dir_all(path)
    });
    String::from_utf8(log).unwrap()
}

#[test]
fn old_builds_beyond_keep_versions_are_removed_oldest_first() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    builds(dir.path(), &["1.0.0", "2.0.0", "3.0.0", "4.0.0"]);
    let removed = RefCell::new(Vec::new());
    let mut log = Vec::new();
    prune_with(dir.path(), "4.0.0", Some("4.0.0"), 2, &mut log, |path| {
        removed
            .borrow_mut()
            .push(path.file_name().unwrap().to_string_lossy().into_owned());
        fs::remove_dir_all(path)
    });
    assert_eq!(
        *removed.borrow(),
        ["1.0.0", "2.0.0"],
        "{}",
        String::from_utf8_lossy(&log)
    );
}

#[test]
fn the_running_version_is_never_removed() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    builds(dir.path(), &["1.0.0", "2.0.0", "3.0.0"]);
    prune(dir.path(), "1.0.0", Some("3.0.0"), 1);
    assert!(dir.path().join("versions/1.0.0/wrq").exists());
}

#[test]
fn the_kept_versions_are_never_removed() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    builds(dir.path(), &["1.0.0", "2.0.0", "3.0.0"]);
    prune(dir.path(), "1.0.0", Some("1.0.0"), 2);
    assert!(dir.path().join("versions/2.0.0/wrq").exists());
    assert!(dir.path().join("versions/3.0.0/wrq").exists());
}

#[test]
fn an_unrecognized_entry_is_kept() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    builds(dir.path(), &["1.0.0"]);
    fs::create_dir(dir.path().join("versions/weird")).unwrap();
    fs::create_dir(dir.path().join("versions/0.9.0")).unwrap();
    builds(dir.path(), &["0.8.0"]);
    fs::write(
        dir.path().join("versions/0.8.0/manifest.toml"),
        "version = 'different'\n",
    )
    .unwrap();
    fs::write(dir.path().join("versions/notes"), "unrecognized").unwrap();
    let log = prune(dir.path(), "1.0.0", Some("1.0.0"), 1);
    for name in ["weird", "0.9.0", "0.8.0", "notes"] {
        assert!(dir.path().join("versions").join(name).exists());
        assert!(log.contains(&format!("versions: kept {name} (unrecognized)")));
    }
}

#[test]
fn image_records_are_never_removed_by_the_builds_prune() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    builds(dir.path(), &["1.0.0", "2.0.0"]);
    fs::write(dir.path().join("versions/1.0.0.sqlite"), "record").unwrap();
    prune(dir.path(), "2.0.0", Some("2.0.0"), 1);
    assert_eq!(
        fs::read(dir.path().join("versions/1.0.0.sqlite")).unwrap(),
        b"record"
    );
}

#[test]
fn one_failing_removal_does_not_stop_the_rest() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    builds(dir.path(), &["1.0.0", "2.0.0", "3.0.0"]);
    let mut log = Vec::new();
    prune_with(dir.path(), "3.0.0", Some("3.0.0"), 1, &mut log, |path| {
        if path.ends_with("1.0.0") {
            Err(std::io::Error::other("refused"))
        } else {
            fs::remove_dir_all(path)
        }
    });
    assert!(dir.path().join("versions/1.0.0").exists());
    assert!(!dir.path().join("versions/2.0.0").exists());
    assert!(String::from_utf8(log).unwrap().contains("refused"));
}

#[test]
fn an_older_launcher_without_a_reported_version_skips_the_build_prune() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    builds(dir.path(), &["1.0.0", "2.0.0"]);
    let log = prune(dir.path(), "2.0.0", None, 1);
    assert!(dir.path().join("versions/1.0.0").exists());
    assert!(log.contains(
        "versions: build prune skipped (the launcher does not report its selected version)"
    ));
    std::env::remove_var(crate::version_inventory::LAUNCHER_VERSION);
    crate::build_retention::run(dir.path(), "2.0.0", 1);
    assert!(dir.path().join("versions/1.0.0").exists());
}

#[test]
fn a_missing_or_unreadable_build_directory_is_not_pruned() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(prune(dir.path(), "2.0.0", Some("2.0.0"), 1).is_empty());
    fs::write(dir.path().join("versions"), "not a directory").unwrap();
    assert!(prune(dir.path(), "2.0.0", Some("2.0.0"), 1).contains("cannot list builds"));
    assert!(prune(dir.path(), "2.0.0", Some("not-a-version"), 1).contains("build prune skipped"));
}

#[test]
fn configured_launcher_drives_the_build_prune() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    builds(dir.path(), &["1.0.0", "2.0.0"]);
    std::env::set_var(crate::version_inventory::LAUNCHER_VERSION, "2.0.0");
    crate::build_retention::run(dir.path(), "2.0.0", 1);
    std::env::remove_var(crate::version_inventory::LAUNCHER_VERSION);
    assert!(!dir.path().join("versions/1.0.0").exists());
}

#[test]
fn update_retention_keeps_the_predecessor_and_failed_versions() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    builds(root, &["1.0.0", "2.0.0", "3.0.0", "4.0.0"]);
    std::env::set_var("WRQ_VERSION", "4.0.0");
    let db = crate::SqliteStore::open(&root.join("state.sqlite")).unwrap();
    db.record_runner_version(&crate::VersionRecord {
        version: "4.0.0".into(),
        replaces: Some("1.0.0".into()),
        ..Default::default()
    })
    .unwrap();
    for index in 0..201 {
        db.record_runner_version(&crate::VersionRecord {
            version: format!("5.0.{index}"),
            ..Default::default()
        })
        .unwrap();
    }
    fs::write(root.join("versions/2.0.0/failed"), "health deadline").unwrap();
    prune(root, "4.0.0", Some("4.0.0"), 1);
    assert!(root.join("versions/1.0.0/wrq").exists());
    assert!(root.join("versions/2.0.0/wrq").exists());
    assert!(!root.join("versions/3.0.0/wrq").exists());
}

#[test]
fn known_good_pins_survive_build_pruning() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    builds(
        root,
        &["1.0.0", "2.0.0", "3.0.0", "4.0.0", "5.0.0", "6.0.0"],
    );
    let mut pins = crate::FallbackPins::default();
    let facts = crate::Facts::of_this_build();
    pins.enroll("1.0.0", &facts);
    pins.enroll("2.0.0", &facts);
    crate::FallbackHistory {
        good: pins,
        count: 1,
        ..Default::default()
    }
    .save(root)
    .unwrap();
    prune(root, "6.0.0", Some("6.0.0"), 3);
    assert!(root.join("versions/1.0.0/wrq").is_file());
    assert!(root.join("versions/2.0.0/wrq").is_file());
    assert!(!root.join("versions/3.0.0").exists());
}

#[test]
fn unreadable_known_good_pins_prevent_build_deletion() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    builds(root, &["1.0.0", "2.0.0"]);
    let history = root.join(crate::STARTUP_FALLBACK_FILE);
    fs::write(&history, "truncated").unwrap();
    let log = prune(root, "2.0.0", Some("2.0.0"), 1);
    assert!(log.contains("cannot read launcher pins"), "{log}");
    assert!(root.join("versions/1.0.0/wrq").is_file());

    fs::remove_file(&history).unwrap();
    fs::create_dir(&history).unwrap();
    let log = prune(root, "2.0.0", Some("2.0.0"), 1);
    assert!(log.contains("cannot read launcher pins"), "{log}");
    assert!(root.join("versions/1.0.0/wrq").is_file());
}

#[test]
fn a_present_history_requires_an_explicit_good_list() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    builds(root, &["1.0.0", "2.0.0", "3.0.0"]);
    let history = root.join(crate::STARTUP_FALLBACK_FILE);
    let mut pins = crate::FallbackHistory::default();
    for version in ["1.0.0", "2.0.0"] {
        pins.good.enroll(version, &crate::Facts::of_this_build());
    }
    for damage in [
        "DROP TABLE pins",
        "DELETE FROM history",
        "DELETE FROM pins WHERE position=0",
        "DELETE FROM pins WHERE position=1",
    ] {
        pins.save(root).unwrap();
        rusqlite::Connection::open(&history)
            .unwrap()
            .execute(damage, [])
            .unwrap();
        let log = prune(root, "3.0.0", Some("3.0.0"), 1);
        assert!(root.join("versions/1.0.0/wrq").is_file());
        assert!(root.join("versions/2.0.0/wrq").is_file());
        assert!(log.contains("cannot read launcher pins"), "{log}");
    }
    crate::FallbackHistory::default().save(root).unwrap();
    prune(root, "3.0.0", Some("3.0.0"), 1);
    assert!(!root.join("versions/1.0.0").exists());
    assert!(!root.join("versions/2.0.0").exists());
}

#[test]
fn the_launchers_selected_version_is_never_removed() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    builds(dir.path(), &["1.0.0", "2.0.0", "3.0.0"]);
    prune(dir.path(), "3.0.0", Some("1.0.0"), 1);
    assert!(dir.path().join("versions/1.0.0/wrq").exists());
}
