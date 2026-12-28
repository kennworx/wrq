use super::*;

#[test]
fn journal_appends_in_order_and_supersedes_only_the_latest_exec() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let record = |source: &str, target: &str| Handover {
        format: 1,
        token: "test".into(),
        pid: 42,
        id: Uuid::new_v4().to_string(),
        source: source.into(),
        target: target.into(),
        exec_failed: None,
    };
    let a = record("1", "2");
    let mut b = record("2", "3");
    a.publish(root, None).unwrap();
    b.publish(root, Some("stale")).unwrap_err();
    b.publish(root, Some(&a.id)).unwrap();
    b.exec_failed = Some("exec failed".into());
    b.publish(root, Some(&b.id)).unwrap();
    let records = Handover::read(root).unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].id, a.id);
    assert_eq!(records[1].id, b.id);
    assert_eq!(records[1].exec_failed, b.exec_failed);
    record("1", "4").publish(root, None).unwrap();
    assert_eq!(Handover::read(root).unwrap().len(), 1);
}

#[test]
fn a_reservation_cannot_overwrite_an_existing_exclusion() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("versions/2")).unwrap();
    reserve(root, "2").unwrap();
    assert!(reserve(root, "2")
        .unwrap_err()
        .to_string()
        .contains("cannot reserve"));
    let marker = pending(root, "2");
    assert!(marker.is_file());
    release(root, "2").unwrap();
    release(root, "2").unwrap();
    fs::create_dir(marker).unwrap();
    release(root, "2").unwrap_err();
}
