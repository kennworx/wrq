use std::fs;

#[test]
fn quint_checkpoint_keeps_emitted_files_for_recovery() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("state");
    let snapshot = root.path().join("snapshot");
    fs::create_dir_all(state.join("emit")).unwrap();
    fs::create_dir_all(&snapshot).unwrap();
    fs::write(state.join("emit/holder_Quint.cfg"), "cfg").unwrap();
    crate::checkpoint::preserve_emitted(&state, &snapshot).unwrap();
    assert_eq!(
        fs::read_to_string(snapshot.join(".wrq-emit/holder_Quint.cfg")).unwrap(),
        "cfg"
    );
    assert_eq!(
        fs::read_to_string(state.join("emit/holder_Quint.cfg")).unwrap(),
        "cfg"
    );
    fs::remove_dir_all(state.join("emit")).unwrap();
    crate::checkpoint::preserve_emitted(&state, &snapshot).unwrap();
}

#[test]
fn quint_recovery_requires_emitted_files_and_tla_does_not() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let snapshot = root.path();
    crate::runner::checkpoint_files(snapshot, true).unwrap_err();
    let tla = crate::runner::checkpoint_files(snapshot, false).unwrap();
    assert_eq!(tla, [(snapshot.to_path_buf(), "/job/state/recover")]);
    fs::create_dir(snapshot.join(".wrq-emit")).unwrap();
    let quint = crate::runner::checkpoint_files(snapshot, true).unwrap();
    assert_eq!(
        quint,
        [
            (snapshot.join(".wrq-emit"), "/job/state/emit"),
            (snapshot.to_path_buf(), "/job/state/recover")
        ]
    );
}

#[test]
fn a_snapshot_costs_the_bytes_of_its_regular_files_at_any_depth() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir_all(root.path().join("a/b")).unwrap();
    fs::write(root.path().join("one"), [0; 10]).unwrap();
    fs::write(root.path().join("a/two"), [0; 20]).unwrap();
    fs::write(root.path().join("a/b/three"), [0; 300]).unwrap();
    std::os::unix::fs::symlink("one", root.path().join("link")).unwrap();
    assert_eq!(
        crate::checkpoint::directory_bytes(root.path()).unwrap(),
        330
    );
    crate::checkpoint::directory_bytes(&root.path().join("missing")).unwrap_err();
}
