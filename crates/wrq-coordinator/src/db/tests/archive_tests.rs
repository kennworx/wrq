use crate::{store_archive, ArchiveLimits};
use base64::{engine::general_purpose::STANDARD, Engine};
use sha2::Digest;
use wrq_core::TlaLimits;

pub(crate) fn archive() -> String {
    archive_files(&[("hello", "hello")])
}

pub(crate) fn archive_files(files: &[(&str, &str)]) -> String {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    for (path, text) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(text.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, path, text.as_bytes()).unwrap();
    }
    STANDARD.encode(tar.into_inner().unwrap().finish().unwrap())
}

#[test]
fn archives_are_deduplicated_and_bounded() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let limits = ArchiveLimits {
        compressed: 4096,
        expanded: 4096,
    };
    let tree = store_archive(dir.path(), &archive(), limits).unwrap();
    assert_eq!(std::fs::read(tree.join("hello")).unwrap(), b"hello");
    assert_eq!(store_archive(dir.path(), &archive(), limits).unwrap(), tree);
    store_archive(dir.path(), "!", limits).unwrap_err();
    store_archive(
        dir.path(),
        &archive(),
        ArchiveLimits {
            compressed: 4,
            expanded: 4096,
        },
    )
    .unwrap_err();
    store_archive(
        dir.path(),
        &archive(),
        ArchiveLimits {
            compressed: 4096,
            expanded: 4,
        },
    )
    .unwrap_err();
    // The cap also cuts the tar's own end blocks, which are read after its last entry.
    let error = store_archive(
        dir.path(),
        &archive_files(&[("other", "other")]),
        ArchiveLimits {
            compressed: 4096,
            expanded: 1100,
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("expanded size cap"), "{error}");
}

fn encoded_entry(name: &str, kind: tar::EntryType, link: Option<&str>) -> String {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_size(0);
    header.set_mode(0o755);
    header.set_entry_type(kind);
    // Raw headers permit testing paths that the safe archive builder correctly refuses to make.
    header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
    if let Some(link) = link {
        header.set_link_name(link).unwrap();
    }
    header.set_cksum();
    tar.append(&header, &b""[..]).unwrap();
    STANDARD.encode(tar.into_inner().unwrap().finish().unwrap())
}

#[test]
fn archive_extraction_validates_paths_types_and_symlinks() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let limits = ArchiveLimits::default();
    for (name, kind, link) in [
        ("../escape", tar::EntryType::Regular, None),
        ("/absolute", tar::EntryType::Regular, None),
        ("fifo", tar::EntryType::Fifo, None),
        ("link", tar::EntryType::Symlink, Some("../outside")),
        ("link", tar::EntryType::Symlink, Some("/outside")),
    ] {
        store_archive(dir.path(), &encoded_entry(name, kind, link), limits).unwrap_err();
    }
    for (name, kind, link) in [
        ("directory", tar::EntryType::Directory, None),
        ("link", tar::EntryType::Symlink, Some("inside")),
        ("dir/link", tar::EntryType::Symlink, Some(".././inside")),
    ] {
        let path = store_archive(dir.path(), &encoded_entry(name, kind, link), limits).unwrap();
        path.join(name).symlink_metadata().unwrap();
    }
}

fn linked_archive(links: &[(&str, &str)]) -> String {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    for (path, link) in links {
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_mode(0o777);
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_link_name(link).unwrap();
        header.set_cksum();
        tar.append_data(&mut header, path, &b""[..]).unwrap();
    }
    STANDARD.encode(tar.into_inner().unwrap().finish().unwrap())
}

#[test]
fn archive_rejects_resolved_link_escapes_in_both_entry_orders() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    for links in [
        vec![("a", "."), ("b", "a/../outside")],
        vec![("b", "a/../outside"), ("a", ".")],
        vec![("a", "."), ("./b", "a/../../outside")],
        vec![("./b", "../outside")],
        vec![("a", "b"), ("b", "a")],
        vec![("a", "."), ("a/b", "../../outside")],
        vec![("same", "safe"), ("./same", "other")],
    ] {
        store_archive(
            dir.path(),
            &linked_archive(&links),
            ArchiveLimits::default(),
        )
        .unwrap_err();
        // A cache populated by the former validator must not bypass the complete link check.
        let encoded = linked_archive(&links);
        let hash = format!(
            "{:x}",
            sha2::Sha256::digest(STANDARD.decode(&encoded).unwrap())
        );
        std::fs::create_dir_all(dir.path().join("archives").join(hash)).unwrap();
        store_archive(dir.path(), &encoded, ArchiveLimits::default()).unwrap_err();
    }
    // A symlink cannot also serve as the parent of another extracted entry.
    let encoded = linked_archive(&[("dir", "destination"), ("dir/child", "inside")]);
    store_archive(dir.path(), &encoded, ArchiveLimits::default()).unwrap_err();
}

#[test]
fn archive_preserves_safe_forward_and_dangling_links() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let encoded = linked_archive(&[
        ("./first", "later/../file"),
        ("later", "dir"),
        ("dir/link", "../missing"),
    ]);
    let tree = store_archive(dir.path(), &encoded, ArchiveLimits::default()).unwrap();
    std::fs::write(tree.join("file"), "internal").unwrap();
    assert_eq!(std::fs::read(tree.join("first")).unwrap(), b"internal");
    assert_eq!(
        std::fs::read_link(tree.join("dir/link")).unwrap(),
        std::path::Path::new("../missing")
    );
}

/// `encoded` with the first byte of its gzip trailer's CRC32 changed: the tar inside is intact.
fn with_bad_checksum(encoded: &str) -> String {
    let mut bytes = STANDARD.decode(encoded).unwrap();
    let crc = bytes.len() - 8;
    bytes[crc] ^= 0xff;
    STANDARD.encode(bytes)
}

/// The tar of a gzip archive is read as a stream that stops at the tar's end blocks, so the gzip
/// trailer is checked by reading on to the end: a corrupt one is refused, as it was before the
/// archive was streamed, for a job's tree and for a model check's inputs.
#[test]
fn an_archive_with_a_corrupt_gzip_trailer_is_refused_for_a_tree_and_for_model_inputs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let limits = ArchiveLimits {
        compressed: 4096,
        expanded: 4096,
    };
    let bad = with_bad_checksum(&archive());
    let error = store_archive(dir.path(), &bad, limits).unwrap_err();
    assert!(error.to_string().contains("checksum"), "{error}");
    assert!(!dir.path().join("archives").exists(), "nothing published");
    let tla = TlaLimits {
        bytes: 4096,
        entries: 8,
    };
    crate::submit::contents(&archive(), limits, tla).unwrap();
    let error = crate::submit::contents(&bad, limits, tla).unwrap_err();
    assert!(error.to_string().contains("checksum"), "{error}");
}
