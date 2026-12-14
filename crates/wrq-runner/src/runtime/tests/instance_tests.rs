use crate::{instance::load, Error};
use std::fs;

#[test]
fn a_runner_keeps_its_instance_id_across_a_restart() {
    let root = tempfile::tempdir().unwrap();
    let first = load(root.path()).unwrap();
    assert_eq!(first.len(), 16);
    assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(load(root.path()).unwrap(), first);
    assert_eq!(
        fs::read_to_string(root.path().join("runner-id")).unwrap(),
        first
    );
    let other = tempfile::tempdir().unwrap();
    assert_ne!(load(other.path()).unwrap(), first);
}

#[test]
fn a_malformed_instance_id_file_is_refused_not_replaced() {
    let root = tempfile::tempdir().unwrap();
    for text in [
        "",
        "short",
        "0123456789ABCDEF",
        "0123456789abcdeg",
        "0123456789abcdef0",
    ] {
        fs::write(root.path().join("runner-id"), text).unwrap();
        let error = load(root.path()).unwrap_err();
        assert!(matches!(error, Error::Invalid(_)), "{text}: {error}");
        assert_eq!(
            fs::read_to_string(root.path().join("runner-id")).unwrap(),
            text
        );
    }
    fs::remove_file(root.path().join("runner-id")).unwrap();
    fs::create_dir(root.path().join("runner-id")).unwrap();
    assert!(matches!(load(root.path()).unwrap_err(), Error::Io(_)));
}
