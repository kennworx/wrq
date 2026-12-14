use crate::{
    docker::ImageInfo,
    image_prune::{
        preview_images_with, prune_images, prune_images_with_log, prune_recorded_with, NeededImages,
    },
    retention_tests::Fake,
};
use std::collections::BTreeMap;

fn recorded() -> wrq_core::Eligibility {
    wrq_core::Eligibility {
        recorded_versions: [
            (
                "0.1.0-1".into(),
                [
                    "shared",
                    "old",
                    "referenced",
                    "fail",
                    "gone",
                    "used",
                    "protected",
                    "current",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            ),
            (
                "0.1.0-2".into(),
                ["fallback".into(), "previous".into()].into(),
            ),
            ("0.1.0-3".into(), ["not-needed".into()].into()),
        ]
        .into(),
        keep: std::collections::BTreeSet::new(),
    }
}

fn needed(previous: Option<&str>) -> NeededImages {
    NeededImages {
        current: "0.1.0-3".into(),
        previous: previous.map(str::to_owned),
        ..NeededImages::default()
    }
}

fn image(id: &str, version: &str, tags: &[&str]) -> ImageInfo {
    ImageInfo {
        id: id.into(),
        size: 1_000_000_000,
        created: None,
        repo_tags: tags.iter().map(|s| (*s).into()).collect(),
        repo_digests: Vec::new(),
        labels: BTreeMap::from([
            ("wrq.managed".into(), "true".into()),
            ("wrq.component".into(), "tla-image".into()),
            ("wrq.version".into(), version.into()),
        ]),
    }
}

#[test]
fn the_automatic_prune_removes_only_unprotected_managed_images() {
    use crate::docker::{Docker, Local};
    use crate::engine::container_engine::{with_engine, MockEngine};
    let engine = std::sync::Arc::new(MockEngine::new());
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let img_json = |id: &str, tags: &[&str], managed: bool, version: Option<&str>| {
        let mut labels = serde_json::Map::new();
        if managed {
            labels.insert("wrq.managed".into(), "true".into());
            labels.insert("wrq.component".into(), "ci-image".into());
        }
        if let Some(v) = version {
            labels.insert("wrq.version".into(), v.into());
        }
        serde_json::json!({
            "Id": id,
            "Size": 100,
            "Created": "1970-01-01T00:00:01Z",
            "RepoTags": tags,
            "RepoDigests": [],
            "Config": { "Labels": labels }
        })
    };
    let job_tags = [
        "localhost/wrq-job:current",
        "localhost/wrq-job:2026.11.10-87752e867d93",
        "localhost/wrq-job:1.0.0",
    ];
    let digest = |hex: &str| format!("sha256:{}", hex.repeat(64));
    let id_tenant = digest("1");
    let id_unknown = digest("2");
    let id_old = digest("3");
    let id_job = digest("4");
    let id_quint = digest("5");
    let id_new = digest("6");
    engine.insert_image(
        &id_tenant,
        img_json(&id_tenant, &["tenant:old"], false, None),
    );
    engine.insert_image(
        &id_unknown,
        img_json(&id_unknown, &["wrq-unknown:1"], true, Some("0.0.1")),
    );
    engine.insert_image(
        &id_old,
        img_json(&id_old, &["wrq-old:1"], true, Some("1.0.0")),
    );
    engine.insert_image(&id_job, img_json(&id_job, &job_tags, true, Some("1.0.0")));
    engine.insert_image(
        &id_quint,
        img_json(&id_quint, &["localhost/wrq-quint:10"], true, Some("1.0.0")),
    );
    engine.insert_image(
        &id_new,
        img_json(&id_new, &["wrq-new:1"], true, Some("2.0.0")),
    );

    std::fs::create_dir(root.path().join("versions")).unwrap();
    for (version, id, job, quint) in [
        ("1.0.0", &id_old, &id_job, &id_quint),
        ("2.0.0", &id_new, &id_new, &id_new),
    ] {
        let names = ["wrq-job:current", "wrq-tla:1", "wrq-quint:10"];
        let needed = serde_json::json!({"wrq-job:current": job, "wrq-tla:1": id, "wrq-quint:10": quint, "wrq-launcher": id});
        std::fs::write(root.path().join(format!("versions/{version}.json")), serde_json::json!({"format":2,"expected":names,"version":version,"recorded_at":1,"needed":needed}).to_string()).unwrap();
    }
    with_engine(engine, || {
        let configured = ["wrq-job:current".into(), "wrq-quint:10".into()];
        let report =
            prune_recorded_with(&Local, root.path(), &["2.0.0".into()], &configured).unwrap();
        let remaining = Local.list_images().unwrap();
        for tag in job_tags.into_iter().chain(["localhost/wrq-quint:10"]) {
            assert!(
                remaining
                    .iter()
                    .any(|image| image.repo_tags.iter().any(|t| t == tag)),
                "configured image lost tag {tag}: {report}"
            );
        }
        assert_eq!(report.removed.len(), 1);
        assert!(!remaining
            .iter()
            .any(|image| image.repo_tags.iter().any(|tag| tag == "wrq-old:1")));
        assert!(remaining
            .iter()
            .any(|image| image.repo_tags.iter().any(|tag| tag == "wrq-new:1")));
        assert!(remaining
            .iter()
            .any(|image| image.repo_tags.iter().any(|tag| tag == "wrq-unknown:1")));
        assert!(remaining
            .iter()
            .any(|image| image.repo_tags.iter().any(|tag| tag == "tenant:old")));
    });
}

#[test]
fn recorded_prune_uses_retained_identities() {
    let root = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    let old = format!("sha256:{}", "a".repeat(64));
    let current = format!("sha256:{}", "b".repeat(64));
    for (version, id) in [("1.0.0", &old), ("2.0.0", &current)] {
        let names = ["wrq-job:current", "wrq-tla:1", "wrq-quint:1"];
        let needed = serde_json::json!({"wrq-job:current": id, "wrq-tla:1": id, "wrq-quint:1": id, "wrq-launcher": id});
        std::fs::write(root.path().join(format!("versions/{version}.json")), serde_json::json!({"format":2,"expected":names,"version":version,"recorded_at":1,"needed":needed}).to_string()).unwrap();
    }
    let docker = Fake::empty();
    let mut tenant = image("tenant", "1.0.0", &["tenant:old"]);
    tenant.labels.clear();
    *docker.images.borrow_mut() = vec![
        image(&old, "1.0.0", &["wrq-a:old"]),
        image(&current, "2.0.0", &["wrq-a:current"]),
        tenant,
    ];
    let report = prune_recorded_with(&docker, root.path(), &["2.0.0".into()], &[]).unwrap();
    assert_eq!(report.removed.len(), 1);
    assert_eq!(docker.images.borrow().len(), 2);
}

#[test]
fn the_unrecorded_outgoing_version_of_the_first_switch_keeps_all_its_images() {
    let docker = Fake::empty();
    *docker.images.borrow_mut() = vec![image("old", "1.0.0", &["wrq-a:old"])];
    let retained = NeededImages {
        current: "2.0.0".into(),
        ..NeededImages::default()
    };
    let report = prune_images(
        &docker,
        &retained,
        1,
        &[],
        false,
        &wrq_core::Eligibility::default(),
    )
    .unwrap();
    assert!(report.removed.is_empty());
    assert_eq!(docker.images.borrow().len(), 1);
}

#[test]
fn the_executor_with_no_recorded_versions_has_no_candidates() {
    let docker = Fake::empty();
    *docker.images.borrow_mut() = vec![image("old", "0.1.0-1", &["wrq-a:old"])];
    let plan = prune_images(
        &docker,
        &needed(None),
        1,
        &[],
        true,
        &wrq_core::Eligibility::default(),
    )
    .unwrap();
    assert_eq!(plan.removed.len(), 0);
    assert_eq!(plan.kept.len(), 1);
}

#[test]
fn preview_refuses_without_recorded_previous_image_identities() {
    let docker = Fake::empty();
    *docker.images.borrow_mut() = vec![image("rollback", "0.1.0-1", &["wrq-a:0.1.0-1"])];
    let error = preview_images_with(&docker, "0.1.0-3", &[]).unwrap_err();
    assert!(error
        .to_string()
        .contains("image retention metadata is not recorded yet"));
    assert_eq!(docker.images.borrow().len(), 1);
}

#[test]
fn retagged_current_image_is_kept_despite_old_label() {
    let docker = Fake::empty();
    *docker.images.borrow_mut() = vec![image("shared", "0.1.0-1", &["wrq-a:0.1.0-3"])];
    let mut retained = needed(None);
    retained
        .by_version
        .insert("0.1.0-3".into(), ["shared".into()].into());
    let report = prune_images(&docker, &retained, 1, &[], false, &recorded()).unwrap();
    assert!(report.removed.is_empty());
    assert_eq!(docker.images.borrow().len(), 1);
}

#[test]
fn caller_ids_and_retained_labels_preserve_images() {
    let docker = Fake::empty();
    *docker.images.borrow_mut() = vec![
        image("shared", "0.1.0-1", &["wrq-a:content"]),
        image("fallback", "0.1.0-2", &["wrq-b:content"]),
        image("old", "0.1.0-1", &["wrq-c:content"]),
        image("not-needed", "0.1.0-3", &["wrq-d:content"]),
    ];
    let mut needed = needed(Some("0.1.0-2"));
    needed
        .by_version
        .insert("0.1.0-3".into(), ["shared".into(), "missing".into()].into());
    needed
        .by_version
        .insert("0.1.0-2".into(), ["fallback".into()].into());
    let report = prune_images(&docker, &needed, 2, &[], false, &recorded()).unwrap();
    assert!(report.failed.is_empty());
    let ids: Vec<_> = docker
        .images
        .borrow()
        .iter()
        .map(|i| i.id.clone())
        .collect();
    assert_eq!(ids, ["shared", "fallback", "not-needed"]);
}

#[test]
fn obsolete_multi_tag_image_is_left_in_place() {
    let docker = Fake::empty();
    *docker.images.borrow_mut() =
        vec![image("old", "0.1.0-1", &["wrq-a:content", "wrq-a:0.1.0-1"])];
    let report = prune_images(&docker, &needed(None), 1, &[], false, &recorded()).unwrap();
    assert_eq!(report.failed.len(), 2);
    assert!(report.removed.is_empty());
    assert_eq!(docker.images.borrow()[0].repo_tags.len(), 2);
}

#[test]
fn image_still_present_after_removal_is_reported_without_forcing() {
    let mut docker = Fake::empty();
    *docker.images.borrow_mut() = vec![image("referenced", "0.1.0-1", &["wrq-a:old"])];
    docker.vanished_image = Some("referenced".into());
    let mut log = String::new();
    let report =
        prune_images_with_log(&docker, &needed(None), 1, &[], false, &mut log, &recorded())
            .unwrap();
    assert!(log.contains("wrq: removed image wrq-a:old (not needed by 0.1.0-3)"));
    assert!(log.contains("wrq: could not remove image referenced: still referenced"));
    assert_eq!(
        report.failed,
        [("referenced".into(), "still referenced".into())]
    );
    assert!(docker.images.borrow().iter().any(|i| i.id == "referenced"));
    assert_eq!(report.removed.len(), 1);
}

#[test]
fn prune_plan_and_execute_independently() {
    let mut docker = Fake::empty();
    let mut tenant = image("tenant", "0.1.0-1", &["tenant:old"]);
    tenant.labels.clear();
    *docker.images.borrow_mut() = vec![
        image("old", "0.1.0-1", &["wrq-a:0.1.0-1"]),
        image("fail", "0.1.0-1", &["wrq-b:0.1.0-1"]),
        image("gone", "0.1.0-1", &[]),
        image("used", "0.1.0-1", &["wrq-d:0.1.0-1"]),
        image("protected", "0.1.0-1", &["wrq-e:0.1.0-1"]),
        image("previous", "0.1.0-2", &["wrq-f:0.1.0-2"]),
        image("current", "0.1.0-3", &["wrq-g:0.1.0-1", "wrq-g:0.1.0-3"]),
        tenant,
    ];
    docker.used_images.insert("used".into());
    docker.fail_image = Some("fail".into());
    docker.vanished_image = Some("gone".into());
    let protected = vec!["wrq-e:0.1.0-1".into()];
    let mut retained = needed(Some("0.1.0-2"));
    retained
        .by_version
        .insert("0.1.0-1".into(), ["current".into()].into());
    retained
        .by_version
        .insert("0.1.0-2".into(), ["previous".into()].into());
    retained
        .by_version
        .insert("0.1.0-3".into(), ["current".into()].into());
    let dry = prune_images(&docker, &retained, 2, &protected, true, &recorded()).unwrap();
    assert_eq!(dry.removed.len(), 3);
    assert!(dry.failed.is_empty());
    assert!(format!("{dry}").contains("would remove wrq-a:0.1.0-1: NotNeeded"));
    assert_eq!(docker.images.borrow().len(), 8);
    let mut log = String::new();
    let report = prune_images_with_log(
        &docker,
        &retained,
        2,
        &protected,
        false,
        &mut log,
        &recorded(),
    )
    .unwrap();
    assert_eq!(log, "wrq: removed image wrq-a:0.1.0-1 (not needed by 0.1.0-3)\nwrq: could not remove image wrq-b:0.1.0-1: injected failure\nwrq: removed image gone (not needed by 0.1.0-3)\n");
    assert_eq!(report.removed.len(), 2);
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.kept.len(), 6);
    assert!(!docker.images.borrow().iter().any(|i| i.id == "old"));
    let images = docker.images.borrow();
    let current = images.iter().find(|i| i.id == "current").unwrap();
    assert_eq!(current.repo_tags, ["wrq-g:0.1.0-1", "wrq-g:0.1.0-3"]);
    assert!(format!("{report}").contains("wrq-b:0.1.0-1"));
}
