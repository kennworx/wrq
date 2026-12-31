use super::{list, prune_candidates, RunnerVersion};
use std::fs;

#[test]
fn retention_candidates_follow_launcher_protocol() {
    type Case<'a> = (&'a [RunnerVersion], &'a str, Option<u32>, &'a [&'a str]);
    let entries = [
        ("1.0.0", 5),
        ("2.0.0", 6),
        ("3.0.0", 8),
        ("4.0.0", 8),
        ("5.0.0", 8),
    ]
    .map(|(version, protocol)| RunnerVersion {
        version: version.into(),
        protocol: Some(protocol),
        ledger_schema: None,
        bad: None,
        skipped: None,
    });
    let mut bad = entries.clone();
    bad[0].bad = Some("refused".into());
    let mut skipped = entries.clone();
    skipped[0].skipped = Some("ledger_schema older".into());
    let cases: &[Case<'_>] = &[
        (&entries[..4], "4.0.0", Some(8), &["1.0.0"]),
        (&entries, "5.0.0", None, &[]),
        (&entries, "1.0.0", Some(8), &["2.0.0"]),
        (&entries, "5.0.0", Some(5), &["2.0.0"]),
        (&bad, "5.0.0", Some(5), &["2.0.0", "1.0.0"]),
        (&skipped, "5.0.0", Some(5), &["2.0.0", "1.0.0"]),
        (&entries, "5.0.0", Some(8), &["2.0.0", "1.0.0"]),
        (&entries[..2], "2.0.0", Some(5), &[]),
    ];
    for (versions, running, protocol, expected) in cases {
        assert_eq!(prune_candidates(versions, running, *protocol), *expected);
    }
}

#[test]
fn missing_volume_and_invalid_entries_are_reported_without_creating_a_ledger() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert_eq!(list(dir.path()).unwrap().len(), 0);
    fs::create_dir_all(dir.path().join("versions/broken")).unwrap();
    fs::write(dir.path().join("versions/file"), "not a directory").unwrap();
    fs::write(dir.path().join("versions/broken/failed"), "switch failed\n").unwrap();
    let listed = list(dir.path()).unwrap();
    assert_eq!(listed.len(), 1);
    let entry = listed.first().unwrap();
    assert_eq!(entry.version, "broken");
    assert_eq!(entry.protocol, None);
    assert_eq!(entry.bad.as_deref(), Some("switch failed"));
    assert!(!dir.path().join("state.sqlite").exists());
}

#[test]
fn bad_marker_reports_its_recorded_newest_even_when_a_newer_version_exists() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir_all(dir.path().join("versions/1.0.0")).unwrap();
    fs::create_dir_all(dir.path().join("versions/2.0.0")).unwrap();
    fs::write(
        dir.path().join("versions/1.0.0/bad"),
        "1.0.0\nconfig refused\n",
    )
    .unwrap();
    let listed = list(dir.path()).unwrap();
    let entry = listed
        .iter()
        .find(|entry| entry.version == "1.0.0")
        .unwrap();
    let bad = entry.bad.as_deref().unwrap();
    assert!(
        bad.contains("config refused") && bad.contains("recorded when newest 1.0.0"),
        "{bad}"
    );
}

#[test]
fn empty_and_truncated_bad_markers_remain_visible() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("versions/1.0.0/bad");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "").unwrap();
    assert_eq!(
        list(dir.path()).unwrap().first().unwrap().bad.as_deref(),
        Some("bad marker is empty")
    );
    fs::write(&path, "1.0.0").unwrap();
    assert_eq!(
        list(dir.path()).unwrap().first().unwrap().bad.as_deref(),
        Some("bad marker has no reason (recorded when newest 1.0.0)")
    );
}

#[test]
fn unreadable_bad_marker_is_reported_as_bad() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir_all(dir.path().join("versions/1.0.0/bad")).unwrap();
    let listed = list(dir.path()).unwrap();
    let bad = listed.first().unwrap().bad.as_deref().unwrap();
    assert!(bad.contains("cannot read bad marker"), "{bad}");
}

#[test]
fn unreadable_volume_or_ledger_is_an_error() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(dir.path().join("versions"), "not a directory").unwrap();
    list(dir.path()).unwrap_err();
    fs::remove_file(dir.path().join("versions")).unwrap();
    fs::create_dir(dir.path().join("versions")).unwrap();
    fs::write(dir.path().join("state.sqlite"), "not a database").unwrap();
    list(dir.path()).unwrap_err();
    fs::remove_file(dir.path().join("state.sqlite")).unwrap();
    fs::create_dir(dir.path().join("state.sqlite")).unwrap();
    list(dir.path()).unwrap_err();
}
