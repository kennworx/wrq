//! TLA content ids, carried over from tlcq's id.rs.
//!
//! The id is the SHA-256 of a manifest: the spec module name; the tarball's
//! paths in order, each with the SHA-256 of its bytes; the options; and the
//! engine's identity (TLC with its jar version, or tlx with its revision).
//! The configuration's name is not in it (the configuration travels as
//! `model/job.cfg`), so renaming a configuration keeps its results.

use std::fmt::Write as _;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::tla_contents::Contents;

/// The jars whose hashes make the jar version, in order.
pub const JARS: [&str; 2] = ["tla2tools.jar", "CommunityModules-deps.jar"];

/// The jar version of the jars in `dir`: the SHA-256 over each jar's name and hash.
/// Each machine computes its own, and the VM refuses a job whose version differs.
pub fn jar_version(dir: &Path) -> std::io::Result<String> {
    let lines = JARS
        .iter()
        .map(|jar| {
            Ok(format!(
                "{jar} {}\n",
                sha256(&std::fs::read(dir.join(jar))?)
            ))
        })
        .collect::<std::io::Result<String>>()?;
    Ok(sha256(lines.as_bytes()))
}

/// The manifest a job's id hashes, its engine's identity last. One line per
/// item, so no two jobs share one.
pub fn manifest(spec: &str, contents: &Contents, options: &[String], identity: &str) -> String {
    let mut m = format!("spec {spec}\n");
    for f in contents.files() {
        writeln!(m, "file {} {}", f.path, sha256(&f.bytes)).expect(TO_STRING);
    }
    for o in options {
        writeln!(m, "option {o}").expect(TO_STRING);
    }
    writeln!(m, "engine {identity}").expect(TO_STRING);
    m
}

/// The id of a manifest: its SHA-256, in hex.
pub fn id(manifest: &str) -> String {
    sha256(manifest.as_bytes())
}

/// The SHA-256 of `bytes`, in lower-case hex.
pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            write!(s, "{b:02x}").expect(TO_STRING);
            s
        })
}

/// Writing to a `String` cannot fail.
const TO_STRING: &str = "writing to a String cannot fail";
