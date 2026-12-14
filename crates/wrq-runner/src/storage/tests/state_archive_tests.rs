use crate::state_archive::{filter, Selection};
use std::{
    fs,
    io::{self, Cursor},
    path::PathBuf,
    time::{Duration, Instant},
};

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

fn legacy_archive() -> Vec<u8> {
    let mut input = Vec::new();
    {
        let mut tar = tar::Builder::new(&mut input);
        let mut data = tar::Header::new_gnu();
        data.set_size(8);
        data.set_mode(0o644);
        data.set_cksum();
        tar.append_data(
            &mut data,
            "state/scratch/checkpoint/queue",
            b"retained".as_slice(),
        )
        .unwrap();
        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Link);
        link.set_size(0);
        link.set_mode(0o644);
        tar.append_link(
            &mut link,
            "state/snapshot-1/checkpoint/queue",
            "state/scratch/checkpoint/queue",
        )
        .unwrap();
        tar.finish().unwrap();
    }
    input
}

#[test]
fn a_selected_legacy_snapshot_recovers_a_hardlinked_file_from_scratch() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = legacy_archive();
    let selection = selected("snapshot-1", "snapshot-1");
    let deadline = Instant::now() + Duration::from_secs(3);
    let index =
        crate::state_archive::index_legacy(Cursor::new(&input), &selection, deadline).unwrap();
    crate::state_archive::filter_indexed(
        Cursor::new(input),
        root.path(),
        &selection,
        &index,
        100,
        deadline,
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(root.path().join("state/snapshot-1/checkpoint/queue")).unwrap(),
        "retained"
    );
    assert!(!root.path().join("state/scratch").exists());
}

#[test]
fn legacy_index_rejects_missing_unsafe_and_cyclic_link_targets() {
    let selection = selected("snapshot-1", "snapshot-1");
    let deadline = Instant::now() + Duration::from_secs(3);
    for links in [
        vec![("state/snapshot-1/checkpoint/a", None)],
        vec![("state/snapshot-1/checkpoint/a", Some("../outside"))],
        vec![
            ("state/snapshot-1/checkpoint/a", Some("state/scratch/b")),
            ("state/scratch/b", Some("../outside")),
        ],
        vec![
            ("state/snapshot-1/checkpoint/a", Some("state/scratch/b")),
            ("state/scratch/b", Some("state/snapshot-1/checkpoint/a")),
        ],
    ] {
        let error = crate::state_archive::index_legacy(
            Cursor::new(linked_archive(&[], &links)),
            &selection,
            deadline,
        )
        .err()
        .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{error}");
    }
}

#[test]
fn legacy_index_ignores_invalid_links_in_discarded_state() {
    let selection = selected("snapshot-1", "snapshot-1");
    let deadline = Instant::now() + Duration::from_secs(3);
    let input = linked_archive(
        &[],
        &[
            ("state/scratch/unused-a", None),
            ("state/scratch/unused-b", Some("../outside")),
        ],
    );
    crate::state_archive::index_legacy(Cursor::new(input), &selection, deadline).unwrap();
}

#[test]
fn legacy_non_snapshot_state_hardlinks_are_preserved_without_scratch() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = linked_archive(
        &[("state/scratch/source", "data")],
        &[("state/series/linked", Some("state/scratch/source"))],
    );
    let selection = selected("snapshot-1", "snapshot-1");
    let deadline = Instant::now() + Duration::from_secs(3);
    let index =
        crate::state_archive::index_legacy(Cursor::new(&input), &selection, deadline).unwrap();
    crate::state_archive::filter_indexed(
        Cursor::new(input),
        root.path(),
        &selection,
        &index,
        100,
        deadline,
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(root.path().join("state/series/linked")).unwrap(),
        "data"
    );
    assert!(!root.path().join("state/scratch").exists());
}

#[test]
fn legacy_link_chains_and_selected_sources_are_materialized() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = linked_archive(
        &[("state/snapshot-1/checkpoint/source", "content")],
        &[
            (
                "state/scratch/middle",
                Some("state/snapshot-1/checkpoint/source"),
            ),
            (
                "state/snapshot-1/checkpoint/alias",
                Some("state/scratch/middle"),
            ),
        ],
    );
    let selection = selected("snapshot-1", "snapshot-1");
    let deadline = Instant::now() + Duration::from_secs(3);
    let index =
        crate::state_archive::index_legacy(Cursor::new(&input), &selection, deadline).unwrap();
    assert_eq!(
        crate::state_archive::filter_indexed(
            Cursor::new(input),
            root.path(),
            &selection,
            &index,
            100,
            deadline
        )
        .unwrap(),
        14
    );
    for name in ["source", "alias"] {
        assert_eq!(
            fs::read_to_string(root.path().join("state/snapshot-1/checkpoint").join(name)).unwrap(),
            "content"
        );
    }
    assert!(!root.path().join("state/scratch").exists());
}

#[test]
fn a_legacy_link_counts_source_bytes_and_refuses_changed_second_pass() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let selection = selected("snapshot-1", "snapshot-1");
    let deadline = Instant::now() + Duration::from_secs(3);
    let input = legacy_archive();
    let index =
        crate::state_archive::index_legacy(Cursor::new(&input), &selection, deadline).unwrap();
    let error = crate::state_archive::filter_indexed(
        Cursor::new(&input),
        root.path(),
        &selection,
        &index,
        7,
        deadline,
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    let changed = archive(&[("snapshot-1/checkpoint/MANIFEST", "new")]);
    let error = crate::state_archive::filter_indexed(
        Cursor::new(changed),
        root.path(),
        &selection,
        &index,
        100,
        deadline,
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn changed_links_and_non_file_sources_are_rejected() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let selection = selected("snapshot-1", "snapshot-1");
    let deadline = Instant::now() + Duration::from_secs(3);
    let index =
        crate::state_archive::index_legacy(Cursor::new(legacy_archive()), &selection, deadline)
            .unwrap();
    let changed = linked_archive(
        &[],
        &[(
            "state/snapshot-1/checkpoint/queue",
            Some("state/scratch/different"),
        )],
    );
    assert_eq!(
        crate::state_archive::filter_indexed(
            Cursor::new(changed),
            root.path(),
            &selection,
            &index,
            100,
            deadline
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::InvalidData
    );
    let mut bad_source = Vec::new();
    {
        let mut tar = tar::Builder::new(&mut bad_source);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        tar.append_link(&mut header, "state/scratch/checkpoint/queue", "elsewhere")
            .unwrap();
        tar.finish().unwrap();
    }
    assert_eq!(
        crate::state_archive::filter_indexed(
            Cursor::new(bad_source),
            root.path(),
            &selection,
            &index,
            100,
            deadline
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn legacy_materialization_refuses_unsafe_paths_and_symlink_parents() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = archive(&[("file", "data")]);
    let mut archive = tar::Archive::new(Cursor::new(input));
    let mut entries = archive.entries().unwrap();
    let mut entry = entries.next().unwrap().unwrap();
    assert_eq!(
        crate::state_archive::materialize(&mut entry, root.path(), &["../escape".into()])
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    let staging = root.path().join("staging");
    let outside = root.path().join("outside");
    fs::create_dir_all(staging.join("state")).unwrap();
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, staging.join("state/snapshot-1")).unwrap();
    let input = legacy_archive();
    let selection = selected("snapshot-1", "snapshot-1");
    let deadline = Instant::now() + Duration::from_secs(3);
    let index =
        crate::state_archive::index_legacy(Cursor::new(&input), &selection, deadline).unwrap();
    assert_eq!(
        crate::state_archive::filter_indexed(
            Cursor::new(input),
            &staging,
            &selection,
            &index,
            100,
            deadline
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::InvalidData
    );
    assert!(!outside.join("checkpoint").exists());
}

#[test]
fn discovery_keeps_recovery_checkpoints_without_records() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    for (n, checkpoint) in ["recover/checkpoint/MANIFEST", "recover/queue.chkpt"]
        .into_iter()
        .enumerate()
    {
        let name = format!("c{n}");
        assert_eq!(
            fake.docker(&["create", "--name", &name, "alpine:3.20"])
                .code,
            0
        );
        fake.mark_exited(&name);
        let input = root.path().join("checkpoint");
        fs::write(&input, "kept").unwrap();
        assert_eq!(
            fake.docker(&[
                "cp",
                input.to_str().unwrap(),
                &format!("{name}:/job/state/{checkpoint}")
            ])
            .code,
            0
        );
        let out = root.path().join(format!("out{n}"));
        crate::state_select::copy(
            &format!("{name}:/job/state"),
            &out,
            1000,
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(out.join("state").join(checkpoint)).unwrap(),
            "kept"
        );
        assert_eq!(fake.docker(&["rm", "--force", &name]).code, 0);
    }
}

#[test]
fn discovery_prefers_tlx_over_tlc_and_ignores_nested_paths() {
    let _shim = docker_shim("#!/bin/sh\nprintf 'A /job/state/scratch/nested/old/queue.chkpt\\nA /job/state/scratch/run/queue.chkpt\\nA /job/state/scratch/checkpoint/MANIFEST\\n'\n");
    assert_eq!(
        crate::state_select::discover("c:/job/state", Instant::now() + Duration::from_secs(2))
            .unwrap(),
        PathBuf::from("scratch/checkpoint")
    );
}

#[test]
fn selected_transfer_preserves_staging_when_copy_is_unreaped() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = root.path().join("snapshot.json");
    fs::write(&input, "12345").unwrap();
    assert_eq!(
        fake.docker(&["cp", input.to_str().unwrap(), "c:/job/state/snapshot.json"])
            .code,
        0
    );
    let out = root.path().join("out");
    crate::bounded::FORCE_UNREAPED.with(|forced| forced.set(true));
    let error =
        crate::state_select::copy("c:/job/state", &out, 2, Duration::from_secs(3)).unwrap_err();
    crate::bounded::FORCE_UNREAPED.with(|forced| forced.set(false));
    assert!(error
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<crate::bounded::OverLimit>())
        .is_some_and(|limit| limit.unreaped));
    assert_eq!(fs::read_dir(out).unwrap().count(), 1);
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_transfer_accepts_empty_records_and_retains_confirmed_recovery() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("recover/checkpoint")).unwrap();
    fs::write(state.join("recover/checkpoint/MANIFEST"), "data").unwrap();
    fs::write(state.join("snapshot.json"), "null").unwrap();
    fs::write(state.join("facts.json"), "{}").unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    crate::state_select::copy(
        "c:/job/state",
        &root.path().join("empty"),
        4096,
        Duration::from_secs(3),
    )
    .unwrap();
    fs::write(
        state.join("facts.json"),
        r#"{"tla":{"checkpoint":"recover"}}"#,
    )
    .unwrap();
    assert_eq!(
        fake.docker(&[
            "cp",
            state.join("facts.json").to_str().unwrap(),
            "c:/job/state/facts.json"
        ])
        .code,
        0
    );
    crate::state_select::copy(
        "c:/job/state",
        &root.path().join("recover"),
        4096,
        Duration::from_secs(3),
    )
    .unwrap();
    assert!(root
        .path()
        .join("recover/state/recover/checkpoint/MANIFEST")
        .exists());
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn facts_copy_retries_silent_failures_and_reports_exhaustion() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let facts = root.path().join("facts.json");
    fs::write(&facts, "{}").unwrap();
    assert_eq!(
        fake.docker(&["cp", facts.to_str().unwrap(), "c:/job/state/facts.json"])
            .code,
        0
    );
    for failures in [1usize, 3] {
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        fake.on_call(move |_engine, op| {
            if op.starts_with("cp ") {
                let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if n <= failures {
                    return Some(Err(io::Error::other("no output")));
                }
            }
            None
        });
        let mut left = 100;
        let result = crate::state_select::fetch(
            "c:/job/state",
            root.path(),
            "facts.json",
            Instant::now() + Duration::from_secs(4),
            &mut left,
        );
        if failures == 1 {
            assert!(result.unwrap());
        } else {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("after 3 attempts: no output"));
        }
    }
    fake.clear_hook();
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_log_copy_drains_padding_before_closing_the_pipe() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let counterexample =
        "Error: invariant inv_safety was violated.\nState 1: <Initial predicate>\n";
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        let mut header = tar::Header::new_gnu();
        header.set_size(counterexample.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "engine.log", counterexample.as_bytes())
            .unwrap();
        builder.finish().unwrap();
    }
    let tar_path = root.path().join("log.tar");
    fs::write(&tar_path, tar_bytes).unwrap();
    let calls = root.path().join("calls");
    // More padding than a pipe can buffer, written after the tar end marker.
    let _shim = docker_shim(&format!(
        "#!/bin/sh\nprintf x >> '{}'\ncat '{}' || exit $?\nexec dd if=/dev/zero bs=65536 count=32 status=none\n",
        calls.display(),
        tar_path.display()
    ));
    let out = root.path().join("out");
    let mut left = 100;
    let copied = crate::state_select::fetch(
        "c:/job/state",
        &out,
        "engine.log",
        Instant::now() + Duration::from_secs(3),
        &mut left,
    );
    assert!(copied.unwrap());
    assert_eq!(fs::read_to_string(calls).unwrap().len(), 1);
    assert_eq!(
        fs::read_to_string(out.join("engine.log")).unwrap(),
        counterexample
    );
    assert_eq!(left, 100 - counterexample.len() as u64);
}

#[test]
fn clearly_missing_facts_are_not_retried() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let mut left = 100;
    let before = fake.calls().len();
    assert!(!crate::state_select::fetch(
        "c:/job/state",
        root.path(),
        "facts.json",
        Instant::now() + Duration::from_secs(3),
        &mut left
    )
    .unwrap());
    assert_eq!(
        fake.calls()[before..]
            .iter()
            .filter(|call| call.contains(":/job/state/facts.json"))
            .count(),
        1
    );
    assert!(fs::read_to_string(root.path().join(".facts-copy-error"))
        .unwrap()
        .contains("after 1 attempt:"));
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_transfer_rejects_invalid_paths_and_large_discovery() {
    let _fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut left = 100;
    assert_eq!(
        crate::state_select::fetch(
            "c:/job/state",
            root.path(),
            "../escape",
            deadline,
            &mut left
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        crate::state_select::discover("invalid", deadline)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    assert!(crate::state_select::missing(&io::Error::other(
        "docker cp: no such file or directory"
    )));
    let fake = crate::MockEngine::install();
    fake.on_call(|_engine, op| {
        if op == "diff c" {
            return Some(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "container diff too large",
            )));
        }
        None
    });
    assert_eq!(
        crate::state_select::discover("c:/job/state", deadline)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn selected_transfer_rejects_invalid_and_missing_checkpoints() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let facts = root.path().join("facts.json");
    for (number, path, kind) in [
        (1, "../outside", io::ErrorKind::InvalidData),
        (2, "unrelated", io::ErrorKind::InvalidData),
        (3, "scratch/missing", io::ErrorKind::NotFound),
    ] {
        fs::write(&facts, format!(r#"{{"tla":{{"checkpoint":"{path}"}}}}"#)).unwrap();
        assert_eq!(
            fake.docker(&["cp", facts.to_str().unwrap(), "c:/job/state/facts.json"])
                .code,
            0
        );
        let output = root.path().join(format!("out-{number}"));
        let error =
            crate::state_select::copy("c:/job/state", &output, 4096, Duration::from_secs(2))
                .unwrap_err();
        assert_eq!(error.kind(), kind);
        assert!(!output.join("state").exists());
    }
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_archive_rejects_unrelated_paths_and_unsafe_links() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let invalid = linked_archive(&[("other/data", "x")], &[]);
    assert_eq!(
        crate::state_select::extract(Cursor::new(invalid), root.path(), "checkpoint", 100)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    let invalid = linked_archive(&[], &[("checkpoint/link", Some("other/data"))]);
    assert_eq!(
        crate::state_select::extract(Cursor::new(invalid), root.path(), "checkpoint", 100)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    fs::create_dir(root.path().join("checkpoint")).unwrap();
    let outside = tempfile::NamedTempFile::new_in("../../tmp").unwrap();
    std::os::unix::fs::symlink(
        outside.path().canonicalize().unwrap(),
        root.path().join("checkpoint/source"),
    )
    .unwrap();
    let invalid = linked_archive(&[], &[("checkpoint/link", Some("checkpoint/source"))]);
    assert_eq!(
        crate::state_select::extract(Cursor::new(invalid), root.path(), "checkpoint", 100)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn selected_archive_preserves_internal_hard_links_and_counts_each_copy() {
    use std::os::unix::fs::MetadataExt;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = linked_archive(
        &[("checkpoint/data", "1234")],
        &[("checkpoint/link", Some("checkpoint/data"))],
    );
    assert_eq!(
        crate::state_select::extract(Cursor::new(input), root.path(), "checkpoint", 8).unwrap(),
        8
    );
    assert_eq!(
        fs::metadata(root.path().join("checkpoint/data"))
            .unwrap()
            .ino(),
        fs::metadata(root.path().join("checkpoint/link"))
            .unwrap()
            .ino()
    );
}

#[test]
fn selected_transfer_keeps_the_pointer_read_before_publication() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("snapshot-1/checkpoint")).unwrap();
    fs::write(state.join("snapshot-1/checkpoint/MANIFEST"), "first").unwrap();
    fs::write(
        state.join("snapshot.json"),
        r#"{"format":2,"generation":1}"#,
    )
    .unwrap();
    let newer = root.path().join("new-pointer");
    fs::write(&newer, r#"{"format":2,"generation":2}"#).unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    let newer_hook = newer.clone();
    let swapped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    fake.on_call(move |engine, op| {
        if op == "cp c:/job/state/snapshot-1"
            && !swapped.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            let _ = engine.docker(&[
                "cp",
                newer_hook.to_str().unwrap(),
                "c:/job/state/snapshot.json",
            ]);
        }
        None
    });
    crate::state_select::copy(
        "c:/job/state",
        &root.path().join("out"),
        1000,
        Duration::from_secs(2),
    )
    .unwrap();
    assert!(
        fs::read_to_string(root.path().join("out/state/snapshot.json"))
            .unwrap()
            .contains("\"generation\":1")
    );
    assert!(root
        .path()
        .join("out/state/snapshot-1/checkpoint/MANIFEST")
        .exists());
    fake.clear_hook();
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_scratch_root_does_not_copy_discarded_siblings() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("scratch/checkpoint")).unwrap();
    fs::write(
        state.join("facts.json"),
        r#"{"tla":{"checkpoint":"scratch"}}"#,
    )
    .unwrap();
    fs::write(state.join("scratch/checkpoint/MANIFEST"), "ok").unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    fake.on_call(|_engine, op| {
        if op == "cp c:/job/state/scratch" {
            return Some(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "copied discarded sibling",
            )));
        }
        None
    });
    crate::state_select::copy(
        "c:/job/state",
        &root.path().join("out"),
        1000,
        Duration::from_secs(2),
    )
    .unwrap();
    assert!(root
        .path()
        .join("out/state/scratch/checkpoint/MANIFEST")
        .exists());
    fake.clear_hook();
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_transfer_counts_all_files_against_one_cap() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("snapshot-1/checkpoint")).unwrap();
    fs::write(
        state.join("snapshot.json"),
        r#"{"format":2,"generation":1}"#,
    )
    .unwrap();
    fs::write(state.join("snapshot-1/checkpoint/MANIFEST"), "12345").unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    let error = crate::state_select::copy(
        "c:/job/state",
        &root.path().join("out"),
        29,
        Duration::from_secs(2),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    assert!(!root.path().join("out/state/snapshot.json").exists());
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_transfer_uses_one_deadline_for_all_requests() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = root.path().join("pointer");
    fs::write(&input, "null").unwrap();
    assert_eq!(
        fake.docker(&["cp", input.to_str().unwrap(), "c:/job/state/snapshot.json"])
            .code,
        0
    );
    fake.on_call(|_engine, _op| {
        crate::clock::sleep_blocking(Duration::from_millis(80));
        None
    });
    let error = crate::state_select::copy(
        "c:/job/state",
        &root.path().join("out"),
        1000,
        Duration::from_millis(130),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    fake.clear_hook();
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn no_records_or_checkpoint_reports_no_recoverable_state() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = root.path().join("input");
    fs::write(&input, "discard").unwrap();
    assert_eq!(
        fake.docker(&["cp", input.to_str().unwrap(), "c:/job/state/scratch/data"])
            .code,
        0
    );
    let err = crate::state_select::copy("c:/job/state", root.path(), 1024, Duration::from_secs(2))
        .unwrap_err();
    assert!(err.to_string().contains("no recoverable state"), "{err}");
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn no_checkpoint_small_files_remain_subject_to_the_copy_cap() {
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
        fake.docker(&["cp", input.to_str().unwrap(), "c:/job/state/engine.log"])
            .code,
        0
    );
    let out = root.path().join("out");
    let error =
        crate::state_select::copy("c:/job/state", &out, 4, Duration::from_secs(2)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    assert!(!out.join("state").exists());
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn settlement_does_not_stream_discarded_scratch() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(state.join("snapshot-1/checkpoint")).unwrap();
    fs::create_dir_all(state.join("scratch")).unwrap();
    fs::write(state.join("scratch/large"), "discard").unwrap();
    fs::write(state.join("snapshot-1/checkpoint/MANIFEST"), "complete").unwrap();
    fs::write(
        state.join("snapshot.json"),
        r#"{"format":2,"generation":1,"elapsed_ms":0}"#,
    )
    .unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    fake.on_call(|_engine, op| {
        if op == "cp c:/job/state" || op == "cp c:/job/state/scratch" {
            return Some(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "copied discarded directory",
            )));
        }
        None
    });
    let output = root.path().join("out");
    fs::create_dir(&output).unwrap();
    crate::state_select::copy("c:/job/state", &output, 1000, Duration::from_secs(2)).unwrap();
    assert_eq!(
        fs::read_to_string(output.join("state/snapshot-1/checkpoint/MANIFEST")).unwrap(),
        "complete"
    );
    fake.clear_hook();
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_transfer_refuses_running_container_before_copy() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let result =
        crate::state_select::copy("c:/job/state", root.path(), 1000, Duration::from_secs(2));
    let calls = fake.calls();
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
    assert!(result.is_err());
    assert!(
        !calls.iter().any(|call| call.starts_with("cp ")),
        "{calls:?}"
    );
}

#[test]
fn selected_transfer_discards_copy_after_container_restart() {
    check_changed_container(false);
}

#[test]
fn selected_transfer_discards_copy_if_container_is_running_afterwards() {
    check_changed_container(true);
}

fn check_changed_container(running_after: bool) {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("snapshot-1")).unwrap();
    fs::write(state.join("snapshot-1/queue.chkpt"), "checkpoint").unwrap();
    fs::write(
        state.join("tlc-snapshot.json"),
        r#"{"format":2,"generation":1,"elapsed_ms":1}"#,
    )
    .unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    let inspected = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let first_json = serde_json::to_vec(&serde_json::json!({
        "State": { "Running": false, "StartedAt": "first", "FinishedAt": "end" }
    }))
    .unwrap();
    let second_json = serde_json::to_vec(&serde_json::json!({
        "State": { "Running": running_after, "StartedAt": "second", "FinishedAt": "end" }
    }))
    .unwrap();
    fake.set_inspect_override(Some(crate::engine::mock_engine::InspectOverride::Raw(
        first_json,
    )));
    fake.on_call(move |engine, op| {
        if op == "inspect c" && inspected.swap(true, std::sync::atomic::Ordering::SeqCst) {
            engine.set_inspect_override(Some(crate::engine::mock_engine::InspectOverride::Raw(
                second_json.clone(),
            )));
        }
        None
    });
    let out = root.path().join("out");
    let error =
        crate::state_select::copy("c:/job/state", &out, 10000, Duration::from_secs(3)).unwrap_err();
    fake.clear_hook();
    fake.set_inspect_override(None);
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
    let text = error.to_string();
    assert!(
        text.contains("c:/job/state") && text.contains("first") && text.contains("second"),
        "{text}"
    );
    assert!(!out.join("state").exists());
}

#[test]
fn selected_transfer_uses_tlc_pointer_not_abandoned_staging() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("snapshot-1")).unwrap();
    fs::create_dir_all(state.join("tlc-snapshot.new.2")).unwrap();
    fs::write(state.join("snapshot-1/queue.chkpt"), "complete").unwrap();
    fs::write(state.join("tlc-snapshot.new.2/queue.chkpt"), "partial").unwrap();
    fs::write(
        state.join("tlc-snapshot.json"),
        r#"{"format":2,"generation":1,"elapsed_ms":1}"#,
    )
    .unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    let out = root.path().join("out");
    crate::state_select::copy("c:/job/state", &out, 1000, Duration::from_secs(2)).unwrap();
    assert_eq!(
        crate::supervisor::checkpoint(&out.join("state")).unwrap(),
        Some("snapshot-1".into())
    );
    assert_eq!(
        fs::read_to_string(out.join("state/snapshot-1/queue.chkpt")).unwrap(),
        "complete"
    );
    assert!(!out.join("state/tlc-snapshot.new.2").exists());
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn tlc_pointer_takes_precedence_over_final_scratch_facts() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("snapshot-7")).unwrap();
    fs::write(state.join("snapshot-7/queue.chkpt"), "complete").unwrap();
    fs::write(
        state.join("facts.json"),
        r#"{"tla":{"checkpoint":"scratch/run"}}"#,
    )
    .unwrap();
    fs::write(
        state.join("tlc-snapshot.json"),
        r#"{"format":2,"generation":7,"elapsed_ms":1}"#,
    )
    .unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    let out = root.path().join("out");
    crate::state_select::copy("c:/job/state", &out, 1000, Duration::from_secs(2)).unwrap();
    assert_eq!(
        crate::supervisor::checkpoint(&out.join("state")).unwrap(),
        Some("snapshot-7".into())
    );
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn legacy_tlc_without_facts_discovers_only_its_checkpoint() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(state.join("scratch/run-a")).unwrap();
    fs::write(state.join("scratch/run-a/queue.chkpt"), "checkpoint").unwrap();
    fs::write(state.join("scratch/large"), "discard").unwrap();
    fs::write(state.join("engine.log"), "Checkpointing completed").unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    fake.on_call(|_engine, op| {
        if op == "cp c:/job/state" || op == "cp c:/job/state/scratch" {
            return Some(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "copied discarded directory",
            )));
        }
        None
    });
    let output = root.path().join("out");
    fs::create_dir(&output).unwrap();
    crate::state_select::copy("c:/job/state", &output, 1000, Duration::from_secs(2)).unwrap();
    assert_eq!(
        fs::read_to_string(output.join("state/scratch/run-a/queue.chkpt")).unwrap(),
        "checkpoint"
    );
    fake.clear_hook();
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn the_archive_filter_drops_scratch_and_obsolete_generations() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = archive(&[
        ("scratch/live", "ignored"),
        ("snapshot-1/checkpoint/MANIFEST", "old"),
        ("snapshot-2/checkpoint/MANIFEST", "current"),
        ("snapshot-3/checkpoint/MANIFEST", "latest"),
        ("engine.log", "log"),
    ]);
    filter(
        Cursor::new(input),
        root.path(),
        &selected("snapshot-2", "snapshot-3"),
        100,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap();
    assert!(!root.path().join("state/scratch").exists());
    assert!(!root.path().join("state/snapshot-1").exists());
    assert!(root
        .path()
        .join("state/snapshot-2/checkpoint/MANIFEST")
        .exists());
    assert!(root
        .path()
        .join("state/snapshot-3/checkpoint/MANIFEST")
        .exists());
    assert_eq!(
        fs::read_to_string(root.path().join("state/engine.log")).unwrap(),
        "log"
    );
}

#[test]
fn the_cap_counts_written_bytes_not_read_bytes() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = archive(&[
        ("scratch/large", "1234567890"),
        ("snapshot-1/checkpoint/MANIFEST", "abcd"),
    ]);
    let count = filter(
        Cursor::new(input),
        root.path(),
        &selected("snapshot-1", "snapshot-1"),
        4,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap();
    assert_eq!(count, 4);
}

#[test]
fn two_retained_generations_plus_scratch_no_longer_exceed_the_cap() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = archive(&[
        ("scratch/live", "123456"),
        ("snapshot-1/checkpoint/MANIFEST", "123456"),
        ("snapshot-2/checkpoint/MANIFEST", "123456"),
    ]);
    assert_eq!(
        filter(
            Cursor::new(input),
            root.path(),
            &selected("snapshot-1", "snapshot-2"),
            12,
            Instant::now() + Duration::from_secs(3)
        )
        .unwrap(),
        12
    );
}

#[test]
fn tlc_keeps_only_the_selected_checkpoint_subtree_of_scratch() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = archive(&[
        ("scratch/run-a/queue.chkpt", "selected"),
        ("scratch/run-a/data", "data"),
        ("scratch/run-b/queue.chkpt", "unselected"),
        ("scratch/live", "ignore"),
    ]);
    filter(
        Cursor::new(input),
        root.path(),
        &selected("scratch/run-a", "scratch/run-a"),
        50,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap();
    assert!(root.path().join("state/scratch/run-a/data").exists());
    assert!(!root.path().join("state/scratch/run-b").exists());
    assert!(!root.path().join("state/scratch/live").exists());
    assert_eq!(
        crate::supervisor::checkpoint(&root.path().join("state"))
            .unwrap()
            .unwrap(),
        PathBuf::from("scratch/run-a")
    );
}

#[test]
fn the_filtered_state_still_resumes_a_tlc_checkpoint() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = archive(&[
        ("scratch/run-a/queue.chkpt", "checkpoint"),
        ("scratch/run-a/data", "retained"),
        ("scratch/run-b/queue.chkpt", "discard"),
    ]);
    filter(
        Cursor::new(input),
        root.path(),
        &selected("scratch/run-a", "scratch/run-a"),
        100,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap();
    let source = root.path().join("state/scratch/run-a");
    let recovery = root.path().join("next/state/recover");
    crate::checkpoint::copy_checkpoint(&source, &recovery).unwrap();
    assert_eq!(
        fs::read_to_string(recovery.join("queue.chkpt")).unwrap(),
        "checkpoint"
    );
    assert_eq!(
        fs::read_to_string(recovery.join("data")).unwrap(),
        "retained"
    );
    assert!(!root.path().join("state/scratch/run-b").exists());
}

#[test]
fn a_deadline_during_the_filtered_copy_publishes_nothing_and_keeps_the_previous_pointer() {
    struct Slow(Cursor<Vec<u8>>);
    impl io::Read for Slow {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            crate::clock::sleep_blocking(Duration::from_millis(2));
            let n = buffer.len().min(16);
            self.0.read(&mut buffer[..n])
        }
    }
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let retained = root.path().join("retained-pointer");
    fs::write(&retained, "previous").unwrap();
    let staging = root.path().join("staging");
    fs::create_dir(&staging).unwrap();
    let input = archive(&[("snapshot-1/checkpoint/MANIFEST", "first")]);
    let error = filter(
        Slow(Cursor::new(input)),
        &staging,
        &selected("snapshot-1", "snapshot-1"),
        100,
        Instant::now() + Duration::from_millis(20),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(fs::read_to_string(retained).unwrap(), "previous");
    assert!(!staging.join("state/snapshot.json").exists());
}

#[test]
fn inspect_stopped_missing_container() {
    let _fake = crate::MockEngine::install();
    let err = crate::state_select::inspect_stopped(
        "missing:/job/state",
        Instant::now() + Duration::from_secs(2),
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}

#[test]
fn run_command_reports_unreaped_over_limit_and_lingering_child() {
    let _shim = docker_shim("#!/bin/sh\necho ok\n");
    crate::bounded::FORCE_UNREAPED.with(|flag| flag.set(true));
    let err = crate::state_archive::run_command::<()>(
        &["diff", "c"],
        Instant::now() + Duration::from_secs(2),
        |_, _| Err(io::Error::new(io::ErrorKind::FileTooLarge, "too big")),
    )
    .unwrap_err();
    crate::bounded::FORCE_UNREAPED.with(|flag| flag.set(false));
    assert_eq!(err.kind(), io::ErrorKind::FileTooLarge);
    assert!(err
        .get_ref()
        .and_then(|e| e.downcast_ref::<crate::bounded::OverLimit>())
        .is_some_and(|limit| limit.unreaped));

    let _slow = docker_shim("#!/bin/sh\nexec sleep 5\n");
    let err = crate::state_archive::run_command(
        &["diff", "c"],
        Instant::now() + Duration::from_millis(20),
        |_, _| Ok(()),
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert!(err
        .get_ref()
        .is_some_and(|e| e.is::<crate::bounded::Unreaped>()));

    // Reader timeout + FORCE_UNREAPED exercises RecvTimeoutError::Timeout and non-size Unreaped.
    crate::bounded::FORCE_UNREAPED.with(|flag| flag.set(true));
    let err = crate::state_archive::run_command(
        &["diff", "c"],
        Instant::now() + Duration::from_millis(20),
        |_, _| {
            crate::clock::sleep_blocking(Duration::from_millis(120));
            Ok(())
        },
    )
    .unwrap_err();
    crate::bounded::FORCE_UNREAPED.with(|flag| flag.set(false));
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);

    // Non-zero exit with stderr and with empty stderr exercises diagnostics formatting.
    let _fail = docker_shim("#!/bin/sh\necho bad-stderr >&2\nexit 2\n");
    let err = crate::state_archive::run_command(
        &["diff", "c"],
        Instant::now() + Duration::from_secs(2),
        |_, _| Ok(()),
    )
    .unwrap_err();
    assert!(err.to_string().contains("bad-stderr"), "{err}");

    let _empty = docker_shim("#!/bin/sh\nexit 3\n");
    let err = crate::state_archive::run_command(
        &["diff", "c"],
        Instant::now() + Duration::from_secs(2),
        |_, _| Ok(()),
    )
    .unwrap_err();
    assert!(err.to_string().contains("no output"), "{err}");
}

#[test]
fn scan_diff_reader_handles_over_16_mib_diff_stream() {
    struct LargeDiffReader {
        remaining_noise_lines: usize,
        emitted_target: bool,
        buf: Vec<u8>,
        pos: usize,
    }

    impl io::Read for LargeDiffReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.pos >= self.buf.len() {
                self.buf.clear();
                self.pos = 0;
                if self.remaining_noise_lines > 0 {
                    let batch = self.remaining_noise_lines.min(512);
                    for _ in 0..batch {
                        self.buf.extend_from_slice(
                            b"C /tmp/noise/deep/nested/path/entry_0123456789abcdef\n",
                        );
                    }
                    self.remaining_noise_lines -= batch;
                } else if !self.emitted_target {
                    self.emitted_target = true;
                    self.buf
                        .extend_from_slice(b"A /job/state/scratch/checkpoint/MANIFEST\n");
                } else {
                    return Ok(0);
                }
            }
            let n = out.len().min(self.buf.len() - self.pos);
            out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    // 340,000 * 53 bytes ≈ 18.0 MiB (> old 16 MiB cap), streamed with O(1) memory.
    let reader = io::BufReader::new(LargeDiffReader {
        remaining_noise_lines: 340_000,
        emitted_target: false,
        buf: Vec::new(),
        pos: 0,
    });
    let found = crate::state_select::scan_diff_reader(reader, "/job/state/").unwrap();
    assert_eq!(found, PathBuf::from("scratch/checkpoint"));
}
