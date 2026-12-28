fn docker_shim(script: &str) -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let docker = dir.path().join("docker");
    fs::write(&docker, script).unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let prior = std::env::var_os("PATH").unwrap_or_default();
    std::env::set_var(
        "PATH",
        std::env::join_paths(
            std::iter::once(dir.path().to_path_buf()).chain(std::env::split_paths(&prior)),
        )
        .unwrap(),
    );
    dir
}

fn archive(files: &[(&str, &str)]) -> Vec<u8> {
    let mut output = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut output);
        for (name, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("state/{name}"), content.as_bytes())
                .unwrap();
        }
        builder.finish().unwrap();
    }
    output
}

fn linked_archive(files: &[(&str, &str)], links: &[(&str, Option<&str>)]) -> Vec<u8> {
    let mut output = Vec::new();
    {
        let mut tar = tar::Builder::new(&mut output);
        for (path, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, *path, content.as_bytes())
                .unwrap();
        }
        for (path, target) in links {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Link);
            header.set_size(0);
            header.set_mode(0o644);
            if let Some(target) = target {
                tar.append_link(&mut header, *path, *target).unwrap();
            } else {
                header.set_cksum();
                tar.append_data(&mut header, *path, io::empty()).unwrap();
            }
        }
        tar.finish().unwrap();
    }
    output
}

fn selected(confirmed: &str, published: &str) -> Selection {
    Selection {
        confirmed: Some(confirmed.into()),
        published: Some(published.into()),
        ..Selection::default()
    }
}

#[test]
fn the_archive_cap_rejects_overflow_and_excess() {
    assert_eq!(
        crate::state_archive::add_size(u64::MAX, 1, u64::MAX)
            .unwrap_err()
            .kind(),
        io::ErrorKind::FileTooLarge
    );
    assert_eq!(
        crate::state_archive::add_size(3, 2, 4).unwrap_err().kind(),
        io::ErrorKind::FileTooLarge
    );
    assert_eq!(crate::state_archive::add_size(3, 2, 5).unwrap(), 5);
}

#[test]
fn archive_selection_rejects_unsafe_and_unrelated_paths() {
    let selection = selected("snapshot-1", "snapshot-2");
    assert!(!selection.keep(std::path::Path::new("outside/file")));
    assert!(!selection.keep(std::path::Path::new("state/../outside")));
    assert!(selection.keep(std::path::Path::new("state")));
    assert!(!selection.keep(std::path::Path::new("state/snapshot.new/partial")));
}

#[test]
fn a_panicking_archive_reader_is_reported_and_its_process_is_stopped() {
    let _shim = docker_shim("#!/bin/sh\nexec sleep 30\n");
    let error = crate::state_archive::run_stream::<()>(
        "c:/job/state",
        Instant::now() + Duration::from_secs(3),
        |_, _| panic!("reader failed"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("reader stopped"), "{error}");
}

#[test]
fn an_unreaped_over_cap_copy_marks_its_partial_state() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = root.path().join("input");
    fs::write(&input, "12345").unwrap();
    assert_eq!(
        fake.docker(&["cp", input.to_str().unwrap(), "c:/job/state/data"])
            .code,
        0
    );
    crate::bounded::FORCE_UNREAPED.with(|forced| forced.set(true));
    let error =
        crate::state_archive::copy_state("c:/job/state", root.path(), 4, Duration::from_secs(3))
            .unwrap_err();
    crate::bounded::FORCE_UNREAPED.with(|forced| forced.set(false));
    assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    assert!(error
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<crate::bounded::OverLimit>())
        .is_some_and(|limit| limit.unreaped));
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn a_stalled_archive_copy_is_killed_and_reaped_at_the_deadline() {
    let _shim = docker_shim("#!/bin/sh\nexec sleep 30\n");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let error = crate::state_archive::copy_state(
        "c:/job/state",
        root.path(),
        100,
        Duration::from_millis(100),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(!error
        .get_ref()
        .is_some_and(|cause| cause.is::<crate::bounded::Unreaped>()));
}

#[test]
fn a_pointer_without_format_is_legacy_and_format_2_is_new() {
    assert!(
        crate::state_archive::pointer_is_legacy(br#"{"generation":1,"elapsed_ms":2}"#).unwrap()
    );
    assert!(!crate::state_archive::pointer_is_legacy(
        br#"{"generation":1,"elapsed_ms":2,"format":2}"#
    )
    .unwrap());
    assert!(crate::state_archive::pointer_is_legacy(br#"{"generation":1,"format":9}"#).is_err());
}

#[test]
fn a_legacy_snapshot_is_filtered_in_two_passes() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = root.path().join("archive.tar");
    let calls = root.path().join("calls");
    fs::write(
        &input,
        archive(&[("snapshot-1/checkpoint/MANIFEST", "one")]),
    )
    .unwrap();
    let _shim = docker_shim(&format!(
        "#!/bin/sh\nprintf x >> '{}'\nexec cat '{}'\n",
        calls.display(),
        input.display()
    ));
    let output = root.path().join("output");
    fs::create_dir(&output).unwrap();
    crate::state_archive::copy_selected(
        "c:/job/state",
        &output,
        selected("snapshot-1", "snapshot-1"),
        None,
        100,
        Duration::from_secs(3),
    )
    .unwrap();
    assert_eq!(fs::read_to_string(calls).unwrap(), "xx");
    assert_eq!(
        fs::read_to_string(output.join("state/snapshot-1/checkpoint/MANIFEST")).unwrap(),
        "one"
    );
}

#[test]
fn the_legacy_index_uses_at_most_a_third_of_the_deadline() {
    let _shim = docker_shim("#!/bin/sh\nexec sleep 30\n");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let started = Instant::now();
    let error = crate::state_archive::copy_selected(
        "c:/job/state",
        root.path(),
        selected("snapshot-1", "snapshot-1"),
        None,
        100,
        Duration::from_millis(1200),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(
        started.elapsed() < Duration::from_millis(950),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_new_format_snapshot_is_filtered_in_one_pass() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = root.path().join("input");
    fs::write(&input, "data").unwrap();
    assert_eq!(
        fake.docker(&[
            "cp",
            input.to_str().unwrap(),
            "c:/job/state/snapshot-1/checkpoint/MANIFEST"
        ])
        .code,
        0
    );
    let output = root.path().join("output");
    fs::create_dir(&output).unwrap();
    crate::state_archive::copy_selected(
        "c:/job/state",
        &output,
        selected("snapshot-1", "snapshot-1"),
        Some(br#"{"generation":1,"format":2}"#),
        100,
        Duration::from_secs(3),
    )
    .unwrap();
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| *call == "cp c:/job/state")
            .count(),
        1
    );
    assert!(output.join("state/snapshot-1/checkpoint/MANIFEST").exists());
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

fn second_pass_deadline(first_delay: &str) {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = root.path().join("archive.tar");
    let marker = root.path().join("first-pass");
    let previous = root.path().join("previous-pointer");
    fs::write(
        &input,
        archive(&[("snapshot-1/checkpoint/MANIFEST", "one")]),
    )
    .unwrap();
    fs::write(&previous, "previous").unwrap();
    let _shim = docker_shim(&format!(
        "#!/bin/sh\nif [ ! -e '{}' ]; then touch '{}'; sleep {}; cat '{}'; else exec sleep 30; fi\n",
        marker.display(),
        marker.display(),
        first_delay,
        input.display()
    ));
    let output = root.path().join("staging");
    fs::create_dir(&output).unwrap();
    let start = Instant::now();
    let error = crate::state_archive::copy_selected(
        "c:/job/state",
        &output,
        selected("snapshot-1", "snapshot-1"),
        None,
        100,
        Duration::from_millis(1500),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(marker.exists(), "first pass did not start");
    assert!(
        start.elapsed() < Duration::from_millis(1900),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(fs::read_to_string(previous).unwrap(), "previous");
    assert!(!output.join("state/snapshot.json").exists());
}

#[test]
fn the_two_passes_share_one_deadline() {
    second_pass_deadline("0.3");
}

#[test]
fn a_deadline_in_the_second_pass_publishes_nothing() {
    second_pass_deadline("0");
}

#[test]
fn archive_symlinks_cannot_redirect_files_outside_the_staging_directory() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let staging = root.path().join("staging");
    fs::create_dir(&staging).unwrap();
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let mut input = Vec::new();
    {
        let mut tar = tar::Builder::new(&mut input);
        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Symlink);
        link.set_size(0);
        link.set_mode(0o777);
        tar.append_link(&mut link, "state/link", &outside).unwrap();
        let mut file = tar::Header::new_gnu();
        file.set_size(4);
        file.set_mode(0o644);
        file.set_cksum();
        tar.append_data(&mut file, "state/link/file", b"evil".as_slice())
            .unwrap();
        tar.finish().unwrap();
    }
    let error = filter(
        Cursor::new(input),
        &staging,
        &Selection::preserve_all(),
        100,
        Instant::now() + Duration::from_secs(3),
    );
    assert!(error.is_err());
    assert!(!outside.join("file").exists());
}

#[test]
fn a_copy_that_finishes_its_tar_but_keeps_running_is_stopped() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = root.path().join("archive.tar");
    fs::write(&input, archive(&[("report", "done")])).unwrap();
    let _shim = docker_shim(&format!(
        "#!/bin/sh\ncat '{}'\nexec sleep 30\n",
        input.display()
    ));
    let error = crate::state_archive::copy_state(
        "c:/job/state",
        root.path(),
        100,
        Duration::from_millis(100),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
}

#[test]
fn preserve_all_counts_hard_link_lengths_against_the_state_copy_cap() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = linked_archive(
        &[("state/data", "12345678")],
        &[("state/link", Some("state/data"))],
    );
    let error = filter(
        Cursor::new(&input),
        root.path(),
        &Selection::preserve_all(),
        8,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    let other = tempfile::tempdir_in("../../tmp").unwrap();
    let written = filter(
        Cursor::new(input),
        other.path(),
        &Selection::preserve_all(),
        16,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap();
    assert_eq!(written, 16);
    assert_eq!(
        fs::read(other.path().join("state/link")).unwrap(),
        b"12345678"
    );
    let invalid = linked_archive(&[], &[("state/link", None)]);
    assert_eq!(
        filter(
            Cursor::new(invalid),
            other.path(),
            &Selection::preserve_all(),
            16,
            Instant::now() + Duration::from_secs(3),
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn hardlink_accounting_refuses_unsafe_targets_and_counts_only_files() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("state");
    fs::create_dir(&state).unwrap();
    fs::write(state.join("data"), "1234").unwrap();
    fs::create_dir(state.join("directory")).unwrap();
    assert_eq!(
        crate::state_archive::hardlink_size(root.path(), std::path::Path::new("state/data"))
            .unwrap(),
        4
    );
    assert_eq!(
        crate::state_archive::hardlink_size(root.path(), std::path::Path::new("state/directory"))
            .unwrap(),
        0
    );
    assert_eq!(
        crate::state_archive::hardlink_size(root.path(), std::path::Path::new("../outside"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    let outside = tempfile::tempdir_in("../../tmp").unwrap();
    std::os::unix::fs::symlink(outside.path(), state.join("escape")).unwrap();
    assert_eq!(
        crate::state_archive::hardlink_size(root.path(), std::path::Path::new("state/escape"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn the_docker_archive_copy_enforces_the_written_byte_cap() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = root.path().join("input");
    fs::write(&input, "12345").unwrap();
    assert_eq!(
        fake.docker(&["cp", input.to_str().unwrap(), "c:/job/state/data"])
            .code,
        0
    );
    let output = root.path().join("output");
    fs::create_dir(&output).unwrap();
    crate::state_archive::copy_state("c:/job/state", &output, 5, Duration::from_secs(3)).unwrap();
    assert_eq!(
        fs::read_to_string(output.join("state/data")).unwrap(),
        "12345"
    );
    let error =
        crate::state_archive::copy_state("c:/job/state", &output, 4, Duration::from_secs(3))
            .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn a_missing_container_source_reports_the_docker_error() {
    let _fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let error = crate::state_archive::copy_state(
        "missing:/job/state",
        root.path(),
        100,
        Duration::from_secs(3),
    )
    .unwrap_err();
    assert!(error.to_string().contains("No such container"), "{error}");
}

#[test]
fn the_copy_path_preserves_every_state_file() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = archive(&[
        ("scratch/live", "scratch"),
        ("snapshot-1/checkpoint/MANIFEST", "snapshot"),
        ("report", "report"),
    ]);
    let selection = Selection::preserve_all();
    filter(
        Cursor::new(input),
        root.path(),
        &selection,
        100,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap();
    for path in ["scratch/live", "snapshot-1/checkpoint/MANIFEST", "report"] {
        assert!(root.path().join("state").join(path).is_file());
    }
}
