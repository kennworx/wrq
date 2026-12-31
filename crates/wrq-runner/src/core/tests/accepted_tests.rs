use crate::{highest_number, number_start, save_coverage, Coverage};

// r[verify jobs.start-number]
#[test]
fn starts_are_numbered_in_order_and_a_repeat_keeps_its_number() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(number_start(root.path(), "a").unwrap(), 1);
    assert_eq!(number_start(root.path(), "b").unwrap(), 2);
    assert_eq!(number_start(root.path(), "a").unwrap(), 1);
    assert_eq!(highest_number(root.path()).unwrap(), 2);
}

// r[verify jobs.start-number]
#[test]
fn the_counter_never_goes_down_and_legacy_records_are_numbered_above_it() {
    let root = tempfile::tempdir().unwrap();
    number_start(root.path(), "a").unwrap();
    number_start(root.path(), "b").unwrap();
    // "a" and "b" retire; "c" and "d" were accepted before the sequence existed.
    std::fs::write(root.path().join("accepted-attempts.json"), r#"["c","d"]"#).unwrap();
    assert_eq!(highest_number(root.path()).unwrap(), 4);
    assert_eq!(highest_number(root.path()).unwrap(), 4);
    assert_eq!(number_start(root.path(), "e").unwrap(), 5);
    // With nothing accepted any longer the counter still holds.
    std::fs::write(root.path().join("accepted-attempts.json"), "[]").unwrap();
    assert_eq!(highest_number(root.path()).unwrap(), 5);
}

#[test]
fn saving_no_coverage_forgets_the_last_one() {
    let root = tempfile::tempdir().unwrap();
    save_coverage(root.path(), None).unwrap();
    let coverage = Coverage {
        instance: "i".into(),
        number: 3,
    };
    save_coverage(root.path(), Some(&coverage)).unwrap();
    assert_eq!(
        crate::accepted::covered(root.path(), "i").unwrap().len(),
        0,
        "no numbers yet"
    );
    number_start(root.path(), "a").unwrap();
    assert_eq!(crate::accepted::covered(root.path(), "i").unwrap().len(), 1);
    save_coverage(root.path(), None).unwrap();
    assert!(crate::accepted::covered(root.path(), "i")
        .unwrap()
        .is_empty());
}

#[test]
fn an_unreadable_or_malformed_record_is_an_error_not_an_empty_one() {
    let root = tempfile::tempdir().unwrap();
    // A directory where the file belongs cannot be read; a torn file cannot be parsed.
    std::fs::create_dir(root.path().join("accepted-numbers.json")).unwrap();
    number_start(root.path(), "a").unwrap_err();
    std::fs::remove_dir(root.path().join("accepted-numbers.json")).unwrap();
    std::fs::write(root.path().join("accepted-attempts.json"), "{").unwrap();
    highest_number(root.path()).unwrap_err();
    std::fs::write(root.path().join("accepted-attempts.json"), "[]").unwrap();
    std::fs::create_dir(root.path().join("live-attempts.json")).unwrap();
    crate::accepted::read_set(root.path(), "live-attempts.json").unwrap_err();
}
