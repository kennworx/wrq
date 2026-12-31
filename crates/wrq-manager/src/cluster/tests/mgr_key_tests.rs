use super::{create_key, load};
use std::{fs, os::unix::fs::symlink};

// r[verify cluster.manager-key]
#[test]
fn mgr_key_competing_creation_keeps_the_installed_identity() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("key");
    let installed = create_key(&path).unwrap().public();
    assert_eq!(create_key(&path).unwrap().public(), installed);
    assert!(create_key(&dir.path().join("a".repeat(300))).is_err());
}

// r[verify cluster.manager-key]
#[test]
fn mgr_key_refuses_non_private_files_without_replacing_them() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("key");
    load(&path, true).unwrap();
    let alias = dir.path().join("alias");
    symlink(&path, &alias).unwrap();
    assert!(load(&alias, true).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let Err(error) = load(&path, true) else {
        panic!("read a key file with mode 0644");
    };
    assert!(error.to_string().contains("mode 0600"));
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o7777,
        0o644
    );
}
