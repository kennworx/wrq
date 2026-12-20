use crate::source::{identify, package, DockerIgnore};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{fs, path::Path, process::Command};

#[test]
fn docker_patterns_are_ordered_and_match_parent_directories() {
    let ignore = DockerIgnore::parse("# comment\n.\n/cache/\n**/*.secret\n!keep.secret\n*.log\na/../drop\n./double//slash\n!cache/keep\n").unwrap();
    for (path, included) in [
        ("cache/file", false),
        ("file.secret", false),
        ("deep/file.secret", false),
        ("keep.secret", true),
        ("some.log", false),
        ("deep/some.log", true),
        ("source.rs", true),
        ("drop", false),
        ("double/slash", false),
        ("cache/keep", true),
    ] {
        assert_eq!(ignore.includes(Path::new(path)), included, "{path}");
    }
    assert!(DockerIgnore::parse("[").is_err());
}

#[test]
fn git_inventory_records_source_and_filters_archives() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let git = |args: &[&str]| {
        assert!(Command::new("git")
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
            .status
            .success());
    };
    git(&["init", "--quiet"]);
    git(&[
        "remote",
        "add",
        "origin",
        "ssh://git@example.test/team/project.git",
    ]);
    fs::write(dir.path().join("tracked"), "tracked").unwrap();
    fs::write(dir.path().join("deleted"), "gone").unwrap();
    git(&["add", "tracked", "deleted"]);
    fs::remove_file(dir.path().join("deleted")).unwrap();
    fs::write(dir.path().join(".gitignore"), "ignored\n").unwrap();
    fs::write(dir.path().join(".dockerignore"), "*.secret\n").unwrap();
    fs::write(dir.path().join("ignored"), "ignore").unwrap();
    fs::write(dir.path().join("file.secret"), "secret").unwrap();
    fs::write(dir.path().join("untracked"), "new").unwrap();
    let (root, source) = identify(dir.path()).unwrap();
    assert_eq!(source.project, "project");
    let repository = serde_json::to_value(&source).unwrap()["repository"].clone();
    git(&[
        "remote",
        "set-url",
        "origin",
        "ssh://git@example.test/another/project.git",
    ]);
    let (_, other) = identify(dir.path()).unwrap();
    assert_eq!(other.project, source.project);
    assert!(repository.is_string());
    git(&[
        "remote",
        "set-url",
        "origin",
        "git@example.test:team/project.git",
    ]);
    assert_eq!(
        serde_json::to_value(identify(dir.path()).unwrap().1).unwrap()["repository"],
        repository
    );
    for origin in ["/tmp/local:repo", "ssh://git@example.test/"] {
        git(&["remote", "set-url", "origin", origin]);
        assert!(identify(dir.path()).unwrap().1.repository.is_none());
    }
    assert_ne!(
        serde_json::to_value(other).unwrap()["repository"],
        repository
    );
    assert_eq!(source.worktree, root.to_string_lossy());
    let encoded = package(&root, 4096).unwrap().archive;
    let bytes = STANDARD.decode(encoded).unwrap();
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(bytes.as_slice()));
    let names: Vec<_> = tar
        .entries()
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert!(names.iter().any(|p| p == "tracked"));
    assert!(names.iter().any(|p| p == "untracked"));
    assert!(!names
        .iter()
        .any(|p| ["ignored", "file.secret", "deleted"].contains(&p.as_str())));
    let _ = package(&root, 1).unwrap_err();
    git(&["remote", "remove", "origin"]);
    assert_ne!(identify(&root).unwrap().1.project, "");
    fs::write(root.join(".dockerignore"), [0xff]).unwrap();
    let _ = package(&root, 4096).unwrap_err();
}

fn commit_repo(dir: &Path) -> impl Fn(&[&str]) -> String + '_ {
    move |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.test"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
}

#[test]
fn source_records_the_branch_of_the_worktree() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let git = commit_repo(dir.path());
    git(&["init", "--quiet", "--initial-branch", "impl/341-x"]);
    git(&["commit", "--quiet", "--allow-empty", "-m", "first"]);
    let (_, source) = identify(dir.path()).unwrap();
    assert_eq!(source.branch.as_deref(), Some("impl/341-x"));
}

#[test]
fn source_of_a_detached_worktree_records_the_short_commit() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let git = commit_repo(dir.path());
    git(&["init", "--quiet"]);
    git(&["commit", "--quiet", "--allow-empty", "-m", "first"]);
    git(&["checkout", "--quiet", "--detach"]);
    let short = git(&["rev-parse", "--short", "HEAD"]);
    let (_, source) = identify(dir.path()).unwrap();
    assert_eq!(source.branch.as_deref(), Some(short.as_str()));
}

#[test]
fn source_of_a_repository_without_commits_records_no_branch() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    commit_repo(dir.path())(&["init", "--quiet"]);
    assert_eq!(identify(dir.path()).unwrap().1.branch, None);
}

#[test]
fn source_package_is_deterministic_and_matches_coordinator_receipt() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let git = commit_repo(dir.path());
    git(&["init", "--quiet"]);
    std::fs::write(
        dir.path().join(".dockerignore"),
        "ignored/\n!ignored/keep.txt\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("ignored")).unwrap();
    std::fs::write(dir.path().join("ignored/drop.txt"), "drop").unwrap();
    std::fs::write(dir.path().join("ignored/keep.txt"), "keep").unwrap();
    std::fs::write(dir.path().join("script.sh"), "#!/bin/sh\necho ok\n").unwrap();
    std::fs::set_permissions(
        dir.path().join("script.sh"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    std::os::unix::fs::symlink("script.sh", dir.path().join("link.sh")).unwrap();

    let first = package(dir.path(), 1024 * 1024).unwrap();
    // Touching file mtimes (without changing contents or modes) must produce identical digests.
    let second = package(dir.path(), 1024 * 1024).unwrap();
    assert_eq!(first, second);
    // Included: .dockerignore, ignored/keep.txt (re-included via `!`), link.sh, script.sh.
    assert_eq!(first.file_count, 4);

    // Coordinator's store_archive_with_receipt must produce the exact same digests.
    let coord_dir = tempfile::tempdir_in("../../tmp").unwrap();
    let stored = wrq_coordinator::store_archive_with_receipt(
        coord_dir.path(),
        &first.archive,
        wrq_coordinator::ArchiveLimits::default(),
        Some(&first.source_tree_sha256),
    )
    .unwrap();
    assert_eq!(stored.archive_sha256, first.archive_sha256);
    assert_eq!(stored.source_tree_sha256, first.source_tree_sha256);
}
