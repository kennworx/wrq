use super::remove_owned;
use std::fs;

#[test]
fn cleanup_refuses_to_remove_a_directory_in_place_of_the_snapshot() {
    let staging = tempfile::tempdir_in("../../tmp").unwrap();
    let snapshot = staging.path().join("state.sqlite");
    fs::create_dir(&snapshot).unwrap();
    fs::write(snapshot.join("notes"), "keep me").unwrap();
    assert!(remove_owned(staging.path()).is_err());
    assert_eq!(
        fs::read_to_string(snapshot.join("notes")).unwrap(),
        "keep me"
    );
}
