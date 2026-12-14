use crate::tla_contents::*;
use std::path::PathBuf;

fn file(path: &str, bytes: &str) -> File {
    File {
        path: path.to_owned(),
        bytes: bytes.as_bytes().to_vec(),
    }
}

fn extends(dirs: &[&str]) -> Vec<PathBuf> {
    dirs.iter().map(PathBuf::from).collect()
}

fn paths(c: &Contents) -> Vec<&str> {
    c.files().iter().map(|f| f.path.as_str()).collect()
}

#[test]
fn collects_modules_extends_and_the_configuration() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let model = root.path().join("juliet");
    let lib = root.path().join("november");
    std::fs::create_dir(&model).unwrap();
    std::fs::create_dir(&lib).unwrap();
    std::fs::write(model.join("Juliet.tla"), "juliet").unwrap();
    std::fs::write(model.join("Juliet_TTrace_1.tla"), "trace").unwrap();
    std::os::unix::fs::symlink("user@host.1234", model.join(".#Juliet.tla")).unwrap();
    std::fs::write(model.join("JA.cfg"), "other cfg").unwrap();
    std::fs::create_dir(model.join("states")).unwrap();
    std::fs::write(lib.join("November.tla"), "november").unwrap();
    let c = collect(
        &model,
        &extends(&["../november"]),
        b"cfg",
        Limits::default(),
    )
    .unwrap();
    assert_eq!(
        paths(&c),
        ["lib/0/November.tla", "model/Juliet.tla", "model/job.cfg"]
    );
    assert_eq!(c.files().last().unwrap().bytes, b"cfg");
}

#[test]
fn a_name_the_vm_refuses_is_refused_at_input() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(dir.path().join("Spec copy.tla"), "").unwrap();
    let err = collect(dir.path(), &extends(&[]), b"", Limits::default()).unwrap_err();
    assert!(
        matches!(err, Error::BadName { ref path } if path == "model/Spec copy.tla"),
        "{err}"
    );
}

#[test]
fn a_link_is_refused() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(dir.path().join("Real.tla"), "").unwrap();
    std::os::unix::fs::symlink(dir.path().join("Real.tla"), dir.path().join("Link.tla")).unwrap();
    let err = collect(dir.path(), &extends(&[]), b"", Limits::default()).unwrap_err();
    assert!(matches!(err, Error::NotAFile { .. }), "{err}");
}

#[test]
fn a_missing_directory_is_a_read_error() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let err = collect(
        &dir.path().join("nope"),
        &extends(&[]),
        b"",
        Limits::default(),
    )
    .unwrap_err();
    assert!(matches!(err, Error::Read { .. }), "{err}");
}

#[test]
fn limits_are_enforced() {
    let limits = Limits {
        bytes: 3,
        entries: 1,
    };
    let two = vec![file("model/a.tla", ""), file("model/b.tla", "")];
    assert!(matches!(
        Contents::new(two, limits),
        Err(Error::TooMany { count: 2, limit: 1 })
    ));
    let big = vec![file("model/a.tla", "1234")];
    assert!(matches!(
        Contents::new(big, limits),
        Err(Error::TooBig { bytes: 4, limit: 3 })
    ));
}

#[test]
fn duplicates_are_refused() {
    let dup = vec![file("model/a.tla", ""), file("model/a.tla", "")];
    assert!(matches!(
        Contents::new(dup, Limits::default()),
        Err(Error::Duplicate { .. })
    ));
}

#[test]
fn safe_paths() {
    assert!(is_safe_path("lib/0/November.tla"));
    for bad in [
        "/abs.tla",
        "model/../x.tla",
        "model/./x.tla",
        "a//b",
        "model/a b.tla",
        "model/ä.tla",
        "",
    ] {
        assert!(!is_safe_path(bad), "{bad}");
    }
}

#[test]
fn the_tarball_is_deterministic_and_holds_the_files() {
    let files = vec![file("model/job.cfg", "cfg"), file("model/A.tla", "a")];
    let c = Contents::new(files, Limits::default()).unwrap();
    let tar = c.tarball().unwrap();
    assert_eq!(tar, c.tarball().unwrap());
    let mut archive = tar::Archive::new(tar.as_slice());
    let read: Vec<(String, Vec<u8>, u64)> = archive
        .entries()
        .unwrap()
        .map(|e| {
            let mut e = e.unwrap();
            let path = e.path().unwrap().to_string_lossy().into_owned();
            let mtime = e.header().mtime().unwrap();
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut e, &mut bytes).unwrap();
            (path, bytes, mtime)
        })
        .collect();
    assert_eq!(
        read,
        [
            ("model/A.tla".to_owned(), b"a".to_vec(), 0),
            ("model/job.cfg".to_owned(), b"cfg".to_vec(), 0)
        ]
    );
}
