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
