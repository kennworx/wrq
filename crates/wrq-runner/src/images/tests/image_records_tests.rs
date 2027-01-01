use crate::docker::Local;
use crate::image_records::{
    expected_for_version, needed_for_versions, record_with, recorded_versions, retention_records,
};

fn expected() -> Vec<String> {
    ["wrq-job:current", "wrq-tla:1", "wrq-quint:1"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn fixture(root: &std::path::Path, version: &str, names: &[String]) -> String {
    let id = format!("sha256:{}", "a".repeat(64));
    let images: Vec<_> = names
        .iter()
        .map(|name| (name.as_str(), id.as_str()))
        .collect();
    crate::MockEngine::record_version_images(root, version, &id, &images).unwrap();
    id
}

#[test]
fn unusable_or_mismatched_records_are_rejected() {
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    assert!(recorded_versions(root.path()).unwrap().is_empty());
    assert!(expected_for_version(root.path(), "1.0.0").is_err());
    std::fs::write(root.path().join("versions"), "not a directory").unwrap();
    assert!(recorded_versions(root.path()).is_err());
    std::fs::remove_file(root.path().join("versions")).unwrap();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    std::fs::write(root.path().join("versions/ignore"), "ignored").unwrap();
    let path = root.path().join("versions/1.0.0.sqlite");
    std::fs::write(&path, "invalid").unwrap();
    assert!(expected_for_version(root.path(), "1.0.0").is_err());
    assert!(recorded_versions(root.path()).unwrap().is_empty());
}

#[test]
fn incomplete_or_corrupt_identities_cannot_make_a_version_eligible() {
    for statement in [
        "UPDATE version_record SET version='2.0.0'",
        "UPDATE version_record SET launcher_id=''",
        "DELETE FROM version_record",
        "DELETE FROM version_image",
        "DELETE FROM version_image WHERE position=1",
        "UPDATE version_image SET position=4 WHERE position=1",
        "UPDATE version_image SET name='other' WHERE position=0",
        "UPDATE version_image SET name='other' WHERE position=2",
        "UPDATE version_image SET image_id=''",
        "UPDATE version_image SET image_id=substr(image_id,8)",
        "UPDATE version_image SET image_id=upper(image_id)",
    ] {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        fixture(root.path(), "1.0.0", &expected());
        let path = root.path().join("versions/1.0.0.sqlite");
        rusqlite::Connection::open(path)
            .unwrap()
            .execute(statement, [])
            .unwrap();
        assert!(
            expected_for_version(root.path(), "1.0.0").is_err(),
            "{statement}"
        );
        assert!(
            recorded_versions(root.path()).unwrap().is_empty(),
            "{statement}"
        );
        assert!(needed_for_versions(root.path(), &["1.0.0".into()], &expected()).is_err());
    }
}

#[test]
fn a_missing_record_among_the_kept_versions_skips_the_whole_prune() {
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    assert!(retention_records(root.path(), &[]).is_err());
    let error = retention_records(root.path(), &["2.0.0".into(), "1.0.0".into()]).unwrap_err();
    assert!(error.to_string().contains("2.0.0"));
}

#[test]
fn the_prune_calls_the_lookup_with_each_versions_own_expected_list() {
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    for (version, tla) in [("1.0.0", "wrq-tla:1"), ("2.0.0", "wrq-tla:2")] {
        let names = ["wrq-job:current", tla, "wrq-quint:1"].map(str::to_owned);
        fixture(root.path(), version, &names);
        assert_eq!(expected_for_version(root.path(), version).unwrap(), names);
    }
    let (needed, eligibility) =
        retention_records(root.path(), &["2.0.0".into(), "1.0.0".into()]).unwrap();
    assert_eq!(needed.by_version.len(), 2);
    assert_eq!(eligibility.recorded_versions.len(), 2);
}

#[test]
fn complete_records_with_expected_names_and_full_ids_are_loaded() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let id = fixture(root.path(), "1.0.0", &expected());
    let result = needed_for_versions(root.path(), &["1.0.0".into()], &expected()).unwrap();
    assert!(result.by_version["1.0.0"].contains(&id));
    let image = wrq_core::ImageInfo {
        id: id.clone(),
        managed: true,
        component: "ci-image".into(),
        version: Some("0.9.0".into()),
        content: None,
        tags: vec!["wrq-job:content".into()],
    };
    let plan = wrq_core::plan_image_prune(
        &[image],
        &result.by_version,
        "1.0.0",
        None,
        1,
        &std::collections::HashSet::<String>::new(),
        &[],
        &wrq_core::Eligibility {
            recorded_versions: [("0.9.0".into(), [id.clone()].into())].into(),
            keep: Default::default(),
        },
    );
    assert_eq!(
        plan.keep,
        [("wrq-job:content".into(), wrq_core::ImagePruneReason::Needed)]
    );
    assert!(plan.remove.is_empty());
}

#[test]
fn launcher_identity_missing_leaves_no_record() {
    let _engine = crate::MockEngine::install();
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let error = record_with(&Local, root.path(), "1.0.0", &expected()).unwrap_err();
    assert!(error
        .to_string()
        .contains("missing names or invalid identities"));
    assert!(!root.path().join("versions/1.0.0.sqlite").exists());
}

#[test]
fn a_partial_inventory_leaves_no_record() {
    let engine = crate::MockEngine::install();
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    engine.image("wrq-job:current", root.path());
    record_with(&Local, root.path(), "1.0.0", &expected()).unwrap_err();
    assert!(!root.path().join("versions/1.0.0.sqlite").exists());
}

#[test]
fn a_second_start_of_the_same_version_does_not_overwrite_the_record() {
    let _engine = crate::MockEngine::install();
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    fixture(root.path(), "1.0.0", &expected());
    let before = std::fs::read(root.path().join("versions/1.0.0.sqlite")).unwrap();
    let mut changed = expected();
    changed.push("extra:tag".into());
    let error = needed_for_versions(root.path(), &["1.0.0".into()], &changed).unwrap_err();
    assert!(error.to_string().contains("expected names mismatch"));
    record_with(&Local, root.path(), "1.0.0", &[]).unwrap();
    assert_eq!(
        before,
        std::fs::read(root.path().join("versions/1.0.0.sqlite")).unwrap()
    );
}

#[test]
fn an_unresolvable_image_name_leaves_no_record() {
    let _engine = crate::MockEngine::install();
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let mut names = expected();
    names.push("missing:tag".into());
    record_with(&Local, root.path(), "1.0.0", &names).unwrap_err();
    assert!(!root.path().join("versions/1.0.0.sqlite").exists());
}

#[test]
fn a_missing_version_record_makes_the_lookup_fail_closed() {
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    needed_for_versions(root.path(), &["1.0.0".into()], &expected()).unwrap_err();
    needed_for_versions(root.path(), &[], &expected()).unwrap_err();
    needed_for_versions(root.path(), &["../invalid".into()], &expected()).unwrap_err();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    std::fs::write(root.path().join("versions/1.0.0.sqlite"), "invalid").unwrap();
    needed_for_versions(root.path(), &["1.0.0".into()], &expected()).unwrap_err();
}

#[test]
fn unified_model_check_image_record_is_accepted() {
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    let expected = vec![
        "wrq-job:current".to_owned(),
        "ghcr.io/martynovs/wrq-model-check:1".to_owned(),
    ];
    fixture(root.path(), "2.0.0", &expected);
    let loaded = needed_for_versions(root.path(), &["2.0.0".into()], &expected).unwrap();
    assert_eq!(loaded.by_version["2.0.0"].len(), 1);
}
