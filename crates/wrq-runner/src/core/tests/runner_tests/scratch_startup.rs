#[test]
fn startup_with_missing_scratch_root_continues_without_scratch() {
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = std::fs::canonicalize(dir.path()).unwrap().join("missing");
    let runner = crate::Runner::new(
        dir.path().join("attempts"),
        crate::RunnerConfig {
            scratch_dir: Some(scratch),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(runner.scratch.is_none());
    assert!(runner.config().scratch_dir.is_some());
}

#[test]
fn startup_creates_instance_scratch_directory() {
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = std::fs::canonicalize(dir.path()).unwrap().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let runner = crate::Runner::new(
        dir.path().join("attempts"),
        crate::RunnerConfig {
            scratch_dir: Some(scratch.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(scratch.join(runner.instance()).is_dir());
    assert!(runner.scratch.is_some());
}

#[test]
fn scratch_startup_diagnostics_name_the_path() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let missing = root.join("missing");
    let error = crate::scratch_dirs::startup(&missing, "instance")
        .err()
        .unwrap();
    assert!(error.contains(&missing.display().to_string()) && error.contains("does not exist"));
    let file = root.join("file");
    std::fs::write(&file, "").unwrap();
    let error = crate::scratch_dirs::startup(&file, "instance")
        .err()
        .unwrap();
    assert!(error.contains(&file.display().to_string()) && error.contains("not a directory"));
    let inaccessible = file.join("child");
    let error = crate::scratch_dirs::startup(&inaccessible, "instance")
        .err()
        .unwrap();
    assert!(
        error.contains(&inaccessible.display().to_string()) && error.contains("cannot inspect")
    );
    let instance = root.join("instance");
    std::fs::write(&instance, "").unwrap();
    let error = crate::scratch_dirs::startup(&root, "instance")
        .err()
        .unwrap();
    assert!(error.contains(&instance.display().to_string()) && error.contains("cannot open"));
}

#[cfg(unix)]
#[test]
fn startup_disables_scratch_when_instance_is_inaccessible() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let instance = root.join("instance");
    std::fs::create_dir(&instance).unwrap();
    std::fs::set_permissions(&instance, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root can access mode-000 directories; the procfs probe below covers the root-run gate.
    if std::fs::read_dir(&instance).is_err() {
        let error = crate::scratch_dirs::startup(&root, "instance")
            .err()
            .unwrap();
        assert!(error.contains(&instance.display().to_string()), "{error}");
    }
    std::fs::set_permissions(&instance, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn scratch_startup_reports_unwritable_root() {
    // procfs does not permit arbitrary files, even to a root process in the gate container.
    let root = std::path::Path::new("/proc");
    let error = crate::scratch_dirs::startup(root, "instance")
        .err()
        .unwrap();
    assert!(error.contains(&root.display().to_string()) && error.contains("not writable"));
    let error = crate::scratch_dirs::check_instance(root).unwrap_err();
    assert!(error.contains("/proc") && error.contains("not writable"));
    let error =
        crate::scratch_dirs::check_instance(&root.join("no-such-wrq-instance")).unwrap_err();
    assert!(error.contains("no-such-wrq-instance") && error.contains("not readable"));
}
