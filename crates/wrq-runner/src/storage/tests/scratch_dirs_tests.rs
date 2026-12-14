use crate::ScratchDirs;
use std::collections::BTreeSet;

#[test]
fn prepares_and_releases_a_run_without_touching_other_instances() {
    let root = tempfile::tempdir().unwrap();
    let dirs = ScratchDirs::new(root.path(), "instance-a").unwrap();
    let other = ScratchDirs::new(root.path(), "instance-b").unwrap();
    let path = dirs.prepare("project", "run", "target").unwrap();
    let keep = other.prepare("project", "run", "target").unwrap();
    assert_eq!(path, root.path().join("instance-a/project/run/target"));
    assert!(path.is_dir());
    dirs.release("project", "run").unwrap();
    assert!(!path.exists());
    assert!(keep.exists());
}

#[test]
fn rejects_invalid_roots_and_non_directories_and_releases_missing_runs() {
    let root = tempfile::tempdir().unwrap();
    assert!(ScratchDirs::new(std::path::Path::new("relative"), "instance").is_err());
    assert!(ScratchDirs::new(&root.path().join("missing"), "instance").is_err());
    let dirs = ScratchDirs::new(root.path(), "instance").unwrap();
    dirs.release("missing", "run").unwrap();
    std::fs::write(root.path().join("instance/file"), "not a directory").unwrap();
    dirs.prepare("file", "run", "target").unwrap_err();
    assert!(dirs.release("file", "run").is_err());
    dirs.prepare("project", "one", "target").unwrap();
    dirs.release("project", "missing").unwrap();
}

#[test]
fn rejects_path_traversal_and_does_not_follow_symlinked_projects() {
    let root = tempfile::tempdir().unwrap();
    let dirs = ScratchDirs::new(root.path(), "instance-a").unwrap();
    dirs.prepare("../escape", "run", "target").unwrap_err();
    dirs.prepare("project", "..", "target").unwrap_err();
    assert!(dirs.release("..", "run").is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.path(), root.path().join("instance-a/link")).unwrap();
        dirs.prepare("link", "run", "target").unwrap_err();
        assert!(dirs.release("link", "run").is_err());
        dirs.sweep(&BTreeSet::new()).unwrap();
        assert!(root.path().join("instance-a/link").is_symlink());
    }
}

#[cfg(unix)]
#[test]
fn sweep_ignores_non_directory_and_non_utf8_entries() {
    use std::os::unix::ffi::OsStringExt;
    let root = tempfile::tempdir().unwrap();
    let dirs = ScratchDirs::new(root.path(), "instance").unwrap();
    let instance = root.path().join("instance");
    std::fs::write(instance.join("file"), "keep").unwrap();
    std::fs::create_dir(instance.join(std::ffi::OsString::from_vec(vec![255]))).unwrap();
    std::fs::create_dir(instance.join("project")).unwrap();
    std::fs::write(instance.join("project/file"), "keep").unwrap();
    std::fs::create_dir(
        instance
            .join("project")
            .join(std::ffi::OsString::from_vec(vec![255])),
    )
    .unwrap();
    dirs.sweep(&BTreeSet::new()).unwrap();
    assert!(instance.join("file").is_file());
    assert!(instance.join("project/file").is_file());
}

#[test]
fn removing_an_empty_parent_tolerates_missing_but_reports_other_errors() {
    let root = tempfile::tempdir().unwrap();
    crate::scratch_dirs::remove_empty(&root.path().join("missing")).unwrap();
    let file = root.path().join("file");
    std::fs::write(&file, "keep").unwrap();
    crate::scratch_dirs::remove_empty(&file).unwrap_err();
}

#[test]
fn aliases_are_rejected_before_they_can_hide_a_live_run_from_sweep() {
    let root = tempfile::tempdir().unwrap();
    let dirs = ScratchDirs::new(root.path(), "instance").unwrap();
    for (project, run, name) in [
        ("project/", "run", "target"),
        ("project", "run/.", "target"),
        ("project", "run", "target/"),
    ] {
        dirs.prepare(project, run, name).unwrap_err();
    }
    let path = dirs.prepare("project", "run", "target").unwrap();
    dirs.sweep(&BTreeSet::new()).unwrap();
    assert!(path.is_dir());
}

#[test]
fn cleanup_removes_empty_projects_but_keeps_live_projects_and_other_instances() {
    let root = tempfile::tempdir().unwrap();
    let dirs = ScratchDirs::new(root.path(), "one").unwrap();
    let other = ScratchDirs::new(root.path(), "two").unwrap();
    let other_path = other.prepare("other", "run", "target").unwrap();
    dirs.prepare("finished", "run", "target").unwrap();
    let sibling = dirs.prepare("finished", "other", "target").unwrap();
    dirs.release("finished", "run").unwrap();
    assert!(sibling.is_dir());
    dirs.release("finished", "other").unwrap();
    assert!(!root.path().join("one/finished").exists());
    let old = ScratchDirs::new(root.path(), "one").unwrap();
    old.prepare("orphan", "run", "target").unwrap();
    old.prepare("shared", "orphan", "target").unwrap();
    let live = old.prepare("shared", "live", "target").unwrap();
    dirs.sweep(&BTreeSet::from([("shared".into(), "live".into())]))
        .unwrap();
    assert!(!root.path().join("one/orphan").exists());
    assert!(live.is_dir());
    assert!(other_path.is_dir());
}

#[test]
fn sweep_keeps_live_and_new_attempts_but_removes_orphans() {
    let root = tempfile::tempdir().unwrap();
    let old = ScratchDirs::new(root.path(), "instance-a").unwrap();
    let live = old.prepare("project", "live", "target").unwrap();
    let orphan = old.prepare("project", "orphan", "target").unwrap();
    let recovered = ScratchDirs::new(root.path(), "instance-a").unwrap();
    let fresh = recovered.prepare("project", "fresh", "target").unwrap();
    recovered
        .sweep(&BTreeSet::from([("project".into(), "live".into())]))
        .unwrap();
    assert!(live.is_dir());
    assert!(fresh.is_dir());
    assert!(!orphan.exists());
}
