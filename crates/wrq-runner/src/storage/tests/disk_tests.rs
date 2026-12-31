use crate::disk::{parse_df, spaces, visible_dir};

#[test]
fn a_single_guarded_filesystem_gets_all_docker_storage() {
    assert_eq!(
        crate::disk::attribute(
            &[crate::disk::FilesystemMount {
                path: "/guard".into(),
                guarded: Some(0)
            }],
            None
        ),
        crate::disk::Attribution::Filesystem(0)
    );
}

#[test]
fn several_filesystems_without_a_mapping_leave_attribution_unknown() {
    let paths = [
        crate::disk::FilesystemMount {
            path: "/first".into(),
            guarded: Some(0),
        },
        crate::disk::FilesystemMount {
            path: "/second".into(),
            guarded: Some(1),
        },
    ];
    assert_eq!(
        crate::disk::attribute(
            &paths,
            crate::disk::resolve_storage_path(&[], std::path::Path::new("/docker")).as_ref()
        ),
        crate::disk::Attribution::Unknown
    );
    assert_eq!(
        crate::disk::attribute(&[], None),
        crate::disk::Attribution::Unknown
    );
}

#[test]
fn a_configured_mapping_resolves_a_host_path() {
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    std::fs::create_dir(root.join("volume")).unwrap();
    std::fs::create_dir(root.join("other")).unwrap();
    let paths = [
        crate::disk::FilesystemMount {
            path: "/first".into(),
            guarded: Some(0),
        },
        crate::disk::FilesystemMount {
            path: root.clone(),
            guarded: Some(1),
        },
        crate::disk::FilesystemMount {
            path: root.join("other"),
            guarded: None,
        },
    ];
    let mounts = [wrq_core::StorageMount {
        host: "/var/lib/containers".into(),
        container: root,
    }];
    assert!(crate::disk::resolve_storage_path(&mounts, std::path::Path::new("relative")).is_none());
    assert!(crate::disk::resolve_storage_path(
        &mounts,
        std::path::Path::new("/var/lib/containers/../escape")
    )
    .is_none());
    assert_eq!(
        crate::disk::attribute(
            &paths,
            crate::disk::resolve_storage_path(
                &mounts,
                std::path::Path::new("/var/lib/containers/volume")
            )
            .as_ref()
        ),
        crate::disk::Attribution::Filesystem(1)
    );
    assert_eq!(
        crate::disk::attribute(
            &paths,
            crate::disk::resolve_storage_path(
                &mounts,
                std::path::Path::new("/var/lib/containers/other")
            )
            .as_ref()
        ),
        crate::disk::Attribution::Unknown
    );
}

#[cfg(unix)]
#[test]
fn attribution_rejects_unverifiable_symlinks_and_missing_paths() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let nested = root.join("nested");
    std::fs::create_dir(&nested).unwrap();
    symlink(&nested, root.join("link")).unwrap();
    let dir = root.file_name().unwrap().to_str().unwrap();
    symlink(format!("../{dir}/nested"), root.join("escape")).unwrap();
    symlink(&nested, root.join("absolute")).unwrap();
    symlink("nested", root.join("relative")).unwrap();
    let filesystems = [
        crate::disk::FilesystemMount {
            path: root.clone(),
            guarded: Some(0),
        },
        crate::disk::FilesystemMount {
            path: nested,
            guarded: Some(1),
        },
    ];
    let mounts = [wrq_core::StorageMount {
        host: "/docker".into(),
        container: root,
    }];
    assert_eq!(
        crate::disk::attribute(
            &filesystems,
            crate::disk::resolve_storage_path(&mounts, std::path::Path::new("/docker/link"))
                .as_ref()
        ),
        crate::disk::Attribution::Unknown
    );
    for name in ["escape", "absolute", "relative"] {
        assert!(crate::disk::resolve_storage_path(
            &mounts,
            std::path::Path::new(&format!("/docker/{name}"))
        )
        .is_none());
    }
    assert_eq!(
        crate::disk::attribute(
            &filesystems,
            crate::disk::resolve_storage_path(&mounts, std::path::Path::new("/docker/nested"))
                .as_ref()
        ),
        crate::disk::Attribution::Filesystem(1)
    );
    assert_eq!(
        crate::disk::attribute(
            &filesystems,
            crate::disk::resolve_storage_path(&mounts, std::path::Path::new("/docker/missing"))
                .as_ref()
        ),
        crate::disk::Attribution::Unknown
    );
}

const LINUX: &str = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/mapper/host1-podman 1000 200 800 20% /var/lib/wrq\n";
const MACOS: &str = "Filesystem 1024-blocks Used Available Capacity iused ifree %iused Mounted on\n/dev/disk3s5 1000 200 800 20% 100 900 10% /System/Volumes/Data\n";

#[test]
fn block_stat_reports_written_sectors_as_bytes() {
    assert_eq!(
        crate::disk::parse_block_stat(
            "  157698 248 4562136 126555 92876 10238 123456 900 0 64592 127455\n"
        ),
        Some(123456 * 512)
    );
    for bad in [
        "",
        "1 2 3",
        "1 2 3 4 5 6 x",
        "1 2 3 4 5 6 18446744073709551615",
    ] {
        assert_eq!(crate::disk::parse_block_stat(bad), None);
    }
}

#[test]
fn df_gives_the_device_its_size_and_what_is_free_in_bytes() {
    for (text, device) in [(LINUX, "/dev/mapper/host1-podman"), (MACOS, "/dev/disk3s5")] {
        let space = parse_df(text, true).unwrap();
        assert_eq!(space.filesystem, device);
        assert_eq!(
            (space.total_bytes, space.free_bytes),
            (1000 * 1024, 800 * 1024)
        );
        parse_df(text, false).unwrap_err();
    }
}

#[test]
fn df_output_that_is_missing_or_invalid_is_refused() {
    for text in [
        "",
        "Filesystem 1024-blocks Used Available Capacity Mounted on\n",
        "fs 1 1\n",
        "fs nope 1 1 0% /\n",
        "fs 1 1 nope 0% /\n",
        "fs 1 1 -1 0% /\n",
        "fs 18446744073709551615 1 1 0% /\n",
        "fs 1 1 18446744073709551615 0% /\n",
    ] {
        assert!(parse_df(text, true).is_err(), "{text}");
    }
    assert_eq!(parse_df("fs 1 1 0 100% /\n", true).unwrap().free_bytes, 0);
}

#[test]
fn one_filesystem_is_reported_once_and_an_unreadable_path_is_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let inner = dir.path().join("inner");
    std::fs::create_dir(&inner).unwrap();
    let found = spaces(&[dir.path().to_path_buf(), inner, dir.path().join("missing")]);
    assert_eq!(found.len(), 1);
    assert!(found[0].total_bytes > 0 && found[0].free_bytes <= found[0].total_bytes);
    assert_eq!(spaces(&[dir.path().join("missing")]).len(), 0);
}

#[test]
fn only_an_absolute_directory_that_exists_is_a_docker_root_the_runner_can_see() {
    let dir = tempfile::tempdir().unwrap();
    let text = format!("{}\n", dir.path().display());
    assert_eq!(visible_dir(&text).as_deref(), Some(dir.path()));
    assert_eq!(visible_dir("/no/such/docker/root\n"), None);
    assert_eq!(visible_dir("relative/path"), None);
    assert_eq!(visible_dir(""), None);
}
