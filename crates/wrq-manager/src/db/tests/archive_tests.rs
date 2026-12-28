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

#[test]
fn source_archive_receipt_binds_regular_executable_and_symlink_entries_and_enforces_expectation() {
    use crate::{
        canonical_git_mode, hash_source_manifest, normalize_sha256_digest,
        store_archive_with_receipt,
    };
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    assert_eq!(canonical_git_mode(0o644), "100644");
    assert_eq!(canonical_git_mode(0o755), "100755");
    assert_eq!(canonical_git_mode(0o700), "100755");

    let bare = "A".repeat(64);
    let expected_norm = format!("sha256:{}", "a".repeat(64));
    assert_eq!(normalize_sha256_digest(&bare).unwrap(), expected_norm);
    assert_eq!(
        normalize_sha256_digest(&format!("sha256:{bare}")).unwrap(),
        expected_norm
    );
    let _ = normalize_sha256_digest("not-a-hash").unwrap_err();

    let mut tar_buf = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_buf);
        let mut f1 = tar::Header::new_gnu();
        f1.set_size(5);
        f1.set_mode(0o644);
        f1.set_cksum();
        builder
            .append_data(&mut f1, "a.txt", &b"hello"[..])
            .unwrap();

        let mut f2 = tar::Header::new_gnu();
        f2.set_size(9);
        f2.set_mode(0o755);
        f2.set_cksum();
        builder
            .append_data(&mut f2, "run.sh", &b"#!/bin/sh"[..])
            .unwrap();

        let mut ln = tar::Header::new_gnu();
        ln.set_entry_type(tar::EntryType::Symlink);
        ln.set_size(0);
        ln.set_mode(0o777);
        ln.set_cksum();
        builder.append_link(&mut ln, "link.txt", "a.txt").unwrap();
        builder.finish().unwrap();
    }
    let mut gz = flate2::GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut gz, &tar_buf).unwrap();
    let compressed = gz.finish().unwrap();
    let encoded = STANDARD.encode(&compressed);

    let mut expected_manifest = BTreeMap::new();
    expected_manifest.insert(
        b"a.txt".to_vec(),
        ("F 100644", format!("{:x}", Sha256::digest(b"hello"))),
    );
    expected_manifest.insert(
        b"link.txt".to_vec(),
        ("L 120000", format!("{:x}", Sha256::digest(b"a.txt"))),
    );
    expected_manifest.insert(
        b"run.sh".to_vec(),
        ("F 100755", format!("{:x}", Sha256::digest(b"#!/bin/sh"))),
    );
    let expected_tree_sha = hash_source_manifest(&expected_manifest);
    let expected_archive_sha = format!("sha256:{:x}", Sha256::digest(&compressed));

    // Mismatched expectation must fail closed before writing anything to `archives/`.
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let err = store_archive_with_receipt(
        dir.path(),
        &encoded,
        ArchiveLimits::default(),
        Some(&"0".repeat(64)),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("source tree digest mismatch"), "{err}");
    assert!(!dir.path().join("archives").exists());

    // Matching expectation (bare hex) succeeds and returns both digests.
    let bare_tree = expected_tree_sha.strip_prefix("sha256:").unwrap();
    let stored = store_archive_with_receipt(
        dir.path(),
        &encoded,
        ArchiveLimits::default(),
        Some(bare_tree),
    )
    .unwrap();
    assert_eq!(stored.archive_sha256, expected_archive_sha);
    assert_eq!(stored.source_tree_sha256, expected_tree_sha);

    // Reusing the already-published tree still returns identical digests.
    let reused = store_archive_with_receipt(
        dir.path(),
        &encoded,
        ArchiveLimits::default(),
        Some(&expected_tree_sha),
    )
    .unwrap();
    assert_eq!(reused, stored);

    // Duplicate regular-file entries at the same path are rejected.
    let mut dup_tar = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut dup_tar);
        for body in [&b"one"[..], &b"two"[..]] {
            let mut hdr = tar::Header::new_gnu();
            hdr.set_size(body.len() as u64);
            hdr.set_mode(0o644);
            hdr.set_cksum();
            builder.append_data(&mut hdr, "dup.txt", body).unwrap();
        }
        builder.finish().unwrap();
    }
    let mut gz = flate2::GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut gz, &dup_tar).unwrap();
    let dup_encoded = STANDARD.encode(gz.finish().unwrap());
    let dup_err =
        store_archive_with_receipt(dir.path(), &dup_encoded, ArchiveLimits::default(), None)
            .unwrap_err()
            .to_string();
    assert!(dup_err.contains("duplicate archive entry"), "{dup_err}");
}
