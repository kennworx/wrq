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

#[expect(
    clippy::needless_pass_by_value,
    reason = "fixtures construct JSON inline"
)]
fn recorded_fixture(expected: Option<Vec<String>>, needed: serde_json::Value) -> bool {
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    let mut record =
        serde_json::json!({"format": 2, "version": "1.0.0", "recorded_at": 1, "needed": needed});
    if let Some(expected) = expected {
        record["expected"] = serde_json::json!(expected);
    }
    std::fs::write(root.path().join("versions/1.0.0.json"), record.to_string()).unwrap();
    recorded_versions(root.path()).unwrap().contains("1.0.0")
}

fn complete_needed() -> serde_json::Value {
    let id = format!("sha256:{}", "a".repeat(64));
    serde_json::json!({"wrq-job:current": id, "wrq-tla:1": id, "wrq-quint:1": id, "wrq-launcher": id})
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
    let path = root.path().join("versions/1.0.0.json");
    std::fs::write(&path, "invalid").unwrap();
    assert!(expected_for_version(root.path(), "1.0.0").is_err());
    for (format, version, needed) in [
        (1, "1.0.0", complete_needed()),
        (2, "2.0.0", complete_needed()),
        (2, "1.0.0", serde_json::json!({})),
    ] {
        std::fs::write(&path, serde_json::json!({"format":format,"expected":expected(),"version":version,"recorded_at":1,"needed":needed}).to_string()).unwrap();
        assert!(expected_for_version(root.path(), "1.0.0").is_err());
        assert!(recorded_versions(root.path()).unwrap().is_empty());
    }
}

#[test]
fn a_record_without_expected_is_not_recorded() {
    assert!(!recorded_fixture(None, complete_needed()));
}

#[test]
fn a_record_without_a_launcher_is_not_recorded() {
    let mut needed = complete_needed();
    needed.as_object_mut().unwrap().remove("wrq-launcher");
    assert!(!recorded_fixture(Some(expected()), needed));
}

#[test]
fn a_record_with_a_missing_expected_name_is_not_recorded() {
    let mut needed = complete_needed();
    needed["wrq-tla:1"] = serde_json::Value::Null;
    assert!(!recorded_fixture(Some(expected()), needed));
}

#[test]
fn an_expected_list_below_the_stable_floor_is_not_recorded() {
    assert!(!recorded_fixture(
        Some(vec!["wrq-job:current".into()]),
        complete_needed()
    ));
}

#[test]
fn a_complete_record_in_the_new_format_is_recorded() {
    assert!(recorded_fixture(Some(expected()), complete_needed()));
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
        let id = format!("sha256:{}", "a".repeat(64));
        let names = vec!["wrq-job:current", tla, "wrq-quint:1"];
        let needed = serde_json::json!({"wrq-job:current": id, tla: id, "wrq-quint:1": id, "wrq-launcher": id});
        std::fs::write(root.path().join(format!("versions/{version}.json")), serde_json::json!({"format":2, "expected":names, "version":version, "recorded_at":1, "needed":needed}).to_string()).unwrap();
    }
    let (needed, eligibility) =
        retention_records(root.path(), &["2.0.0".into(), "1.0.0".into()]).unwrap();
    assert_eq!(needed.by_version.len(), 2);
    assert_eq!(eligibility.recorded_versions.len(), 2);
}

#[test]
fn incomplete_and_invalid_image_records_fail_closed() {
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    let path = root.path().join("versions/1.0.0.json");
    let id = format!("sha256:{}", "a".repeat(64));
    let expected = expected();
    for needed in [
        serde_json::json!({"wrq-job:current": id, "wrq-tla:1": id, "wrq-quint:1": id}),
        serde_json::json!({"wrq-job:current": id, "wrq-launcher": id, "wrq-quint:1": id}),
        serde_json::json!({"wrq-job:current": "", "wrq-launcher": id, "wrq-tla:1": id, "wrq-quint:1": id}),
        serde_json::json!({"wrq-job:current": "a".repeat(64), "wrq-launcher": id, "wrq-tla:1": id, "wrq-quint:1": id}),
        serde_json::json!({"wrq-job:current": format!("sha256:{}", "A".repeat(64)), "wrq-launcher": id, "wrq-tla:1": id, "wrq-quint:1": id}),
    ] {
        std::fs::write(
            &path,
            serde_json::json!({"format":2, "expected":expected, "version":"1.0.0", "recorded_at":1, "needed":needed}).to_string(),
        )
        .unwrap();
        needed_for_versions(root.path(), &["1.0.0".into()], &expected).unwrap_err();
    }
}

#[test]
fn complete_records_with_expected_names_and_full_ids_are_loaded() {
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    let id = format!("sha256:{}", "a".repeat(64));
    let needed = serde_json::json!({"wrq-job:current": id, "wrq-launcher": id, "wrq-tla:1": id, "wrq-quint:1": id});
    std::fs::write(
        root.path().join("versions/1.0.0.json"),
        serde_json::json!({"format":2, "expected":expected(), "version":"1.0.0", "recorded_at":1, "needed":needed}).to_string(),
    )
    .unwrap();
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
    assert!(!root.path().join("versions/1.0.0.json").exists());
}

#[test]
fn a_partial_inventory_leaves_no_record() {
    let engine = crate::MockEngine::install();
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    engine.image("wrq-job:current", root.path());
    record_with(&Local, root.path(), "1.0.0", &expected()).unwrap_err();
    assert!(!root.path().join("versions/1.0.0.json").exists());
}

#[test]
fn a_second_start_of_the_same_version_does_not_overwrite_the_record() {
    let _engine = crate::MockEngine::install();
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    let before = serde_json::json!({"format":2,"expected":expected(),"version":"1.0.0","recorded_at":1,"needed":complete_needed()}).to_string().into_bytes();
    std::fs::write(root.path().join("versions/1.0.0.json"), &before).unwrap();
    let mut changed = expected();
    changed.push("extra:tag".into());
    let error = needed_for_versions(root.path(), &["1.0.0".into()], &changed).unwrap_err();
    assert!(error.to_string().contains("expected names mismatch"));
    record_with(&Local, root.path(), "1.0.0", &[]).unwrap();
    assert_eq!(
        before,
        std::fs::read(root.path().join("versions/1.0.0.json")).unwrap()
    );
}

#[test]
fn an_unresolvable_image_name_leaves_no_record() {
    let _engine = crate::MockEngine::install();
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let mut names = expected();
    names.push("missing:tag".into());
    record_with(&Local, root.path(), "1.0.0", &names).unwrap_err();
    assert!(!root.path().join("versions/1.0.0.json").exists());
}

#[test]
fn a_missing_version_record_makes_the_lookup_fail_closed() {
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    needed_for_versions(root.path(), &["1.0.0".into()], &expected()).unwrap_err();
    needed_for_versions(root.path(), &[], &expected()).unwrap_err();
    needed_for_versions(root.path(), &["../invalid".into()], &expected()).unwrap_err();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    std::fs::write(root.path().join("versions/1.0.0.json"), "invalid").unwrap();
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
    let id = format!("sha256:{}", "a".repeat(64));
    let needed = serde_json::json!({
        "wrq-job:current": id,
        "ghcr.io/martynovs/wrq-model-check:1": id,
        "wrq-launcher": id,
    });
    std::fs::write(
        root.path().join("versions/2.0.0.json"),
        serde_json::json!({"format":2,"expected":expected,"version":"2.0.0","recorded_at":1,"needed":needed})
            .to_string(),
    )
    .unwrap();
    let loaded = needed_for_versions(root.path(), &["2.0.0".into()], &expected).unwrap();
    assert_eq!(loaded.by_version["2.0.0"].len(), 1);
}
