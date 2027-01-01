use super::*;
use std::os::unix::fs::PermissionsExt;

pub(crate) fn write_intent(
    root: &Path,
    previous: &str,
    target: &str,
    schema: u32,
    admitted: &[&str],
) -> OpenApply {
    let intent = OpenApply {
        previous: previous.into(),
        target: target.into(),
        schema,
        interrupted: false,
        admitted: admitted.iter().map(|id| (*id).into()).collect(),
    };
    snapshot_db::publish(&root.join(SWITCH_INTENT), |db| intent.write(db)).unwrap();
    intent
}

#[test]
fn a_lost_admission_refuses_recovery_instead_of_skipping_the_health_check() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let intent = write_intent(
        root,
        "1.2.3",
        "2.3.4",
        crate::LEDGER_SCHEMA,
        &["runner-b", "runner-a"],
    );
    assert_eq!(OpenApply::read(root).unwrap().unwrap(), intent);
    let path = root.join(SWITCH_INTENT);
    let db = Connection::open(&path).unwrap();
    db.execute("DELETE FROM admitted WHERE position=1", [])
        .unwrap();
    assert!(OpenApply::recover(root, "2.3.4")
        .unwrap_err()
        .to_string()
        .contains("incomplete admitted job list"));
    assert!(path.exists());
}

include!("update_apply_tests/apply_guards_and_backup.rs");
include!("update_apply_tests/handoff_and_startup.rs");
include!("update_apply_tests/health_and_recovery.rs");
