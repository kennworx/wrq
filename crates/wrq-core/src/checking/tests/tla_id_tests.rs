use crate::tla_contents::{Contents, File, Limits};
use crate::tla_id::*;

fn contents(files: &[(&str, &str)]) -> Contents {
    let files = files
        .iter()
        .map(|(p, b)| File {
            path: (*p).to_owned(),
            bytes: b.as_bytes().to_vec(),
        })
        .collect();
    Contents::new(files, Limits::default()).unwrap()
}

#[test]
fn sha256_of_a_known_string() {
    assert_eq!(
        sha256(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn the_manifest_lists_spec_files_options_and_engine() {
    let c = contents(&[("model/job.cfg", "cfg"), ("model/A.tla", "a")]);
    let m = manifest("A", &c, &["-deadlock".to_owned()], "tlc J");
    assert_eq!(
        m,
        format!(
            "spec A\nfile model/A.tla {}\nfile model/job.cfg {}\noption -deadlock\nengine tlc J\n",
            sha256(b"a"),
            sha256(b"cfg")
        )
    );
}

// r[verify jobs.model-identity]
#[test]
fn the_id_follows_what_is_checked() {
    let base = contents(&[("model/job.cfg", "cfg"), ("model/A.tla", "a")]);
    let id_of = |spec, c: &Contents, opts: &[String], jar| id(&manifest(spec, c, opts, jar));
    let one = id_of("A", &base, &[], "J");
    assert_eq!(one.len(), 64);
    assert_eq!(one, id_of("A", &base, &[], "J"));
    assert_ne!(one, id_of("B", &base, &[], "J"));
    assert_ne!(one, id_of("A", &base, &["-deadlock".to_owned()], "J"));
    assert_ne!(one, id_of("A", &base, &[], "K"));
    assert_ne!(
        id_of("A", &base, &[], "tlc J"),
        id_of("A", &base, &[], "tlx J")
    );
    let edited = contents(&[("model/job.cfg", "cfg2"), ("model/A.tla", "a")]);
    assert_ne!(one, id_of("A", &edited, &[], "J"));
}

#[test]
fn the_jar_version_hashes_both_jars() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    for jar in JARS {
        std::fs::write(dir.path().join(jar), jar).unwrap();
    }
    let v = jar_version(dir.path()).unwrap();
    assert_eq!(v.len(), 64);
    std::fs::write(dir.path().join(JARS[1]), "changed").unwrap();
    assert_ne!(v, jar_version(dir.path()).unwrap());
}

#[test]
fn a_missing_jar_is_an_error() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    jar_version(dir.path()).unwrap_err();
}
