//! Linux workspace CI gives the runner the `wrq` it just built as its supervisor, the binary the
//! runner installs in every TLA and Quint job as it does on a host; the image supplies the engines.
use std::path::PathBuf;

pub fn binary() -> Option<PathBuf> {
    cfg!(target_os = "linux").then(|| {
        let executable = std::env::current_exe().unwrap();
        let binary = executable.parent().unwrap().parent().unwrap().join("wrq");
        assert!(
            binary.is_file(),
            "run workspace tests so Cargo builds the wrq binary"
        );
        binary
    })
}
