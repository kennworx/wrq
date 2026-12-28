#[test]
fn a_request_without_host_still_parses() {
    let mut value = serde_json::to_value(Request::new("images-inventory")).unwrap();
    value.as_object_mut().unwrap().remove("host");
    let request: Request = serde_json::from_value(value).unwrap();
    assert!(request.host.is_none());
}

#[test]
fn a_combined_service_rejects_a_different_host() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.local_host = Some("local".into());
    let mut request = Request::new("images-inventory");
    request.host = Some("not-this-host".into());
    let error = coordinator.handle(&request, 0).unwrap_err().to_string();
    assert!(error.contains("not-this-host"), "{error}");
    assert!(fake.calls().is_empty());
}

#[test]
fn adoption_requires_preview_host_from_the_same_service() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.local_host = Some("first".into());
    let preview = coordinator
        .handle(&Request::new("images-inventory"), 0)
        .unwrap();
    assert_eq!(preview.host.as_deref(), Some("first"));
    coordinator.local_host = Some("second".into());
    for host in [None, Some("first")] {
        let mut request = Request::new("images-adopt-host");
        request.host = host.map(str::to_owned);
        request.image_ids = Some(vec![]);
        assert!(coordinator.handle(&request, 0).is_err());
    }
    assert!(!fake.calls().iter().any(|call| call.contains("image rm")));
}

#[test]
fn coordinator_images_plan_refuses_without_retention_metadata() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image("wrq-job:current", dir.path());
    let config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let error = coordinator
        .handle(&Request::new("images-plan"), 1)
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("image retention metadata is not recorded yet"));
    let inventory = coordinator
        .handle(&Request::new("images-inventory"), 1)
        .unwrap()
        .image_inventory
        .unwrap();
    assert!(inventory.contains("unlabelled wrq-job:current"));
    assert_eq!(fake.docker(&["image", "rm", "wrq-job:current"]).code, 0);
}

#[test]
fn a_pool_coordinator_refuses_adoption_as_unsupported() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
    let error = coordinator
        .handle(&Request::new("images-adopt-preview"), 1)
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("unsupported: regenerate the preview"));
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn adoption_and_preview_use_the_combined_service_policy() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image("wrq-old:latest", dir.path());
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.local_host = Some("local".into());
    let mut request = Request::new("images-inventory");
    request.min_age_s = Some(0);
    let preview = coordinator.handle(&request, u64::MAX).unwrap();
    assert!(preview.image_inventory.unwrap().contains("wrq-old"));
    request.image_ids = Some(
        preview
            .adoption_preview
            .unwrap()
            .images
            .into_iter()
            .map(|image| image.id)
            .collect(),
    );
    assert!(!fake.calls().iter().any(|call| call.contains("image rm")));
    request.verb = "images-adopt-host".into();
    request.host = Some("local".into());
    let report = coordinator
        .handle(&request, u64::MAX)
        .unwrap()
        .adopt_report
        .unwrap();
    assert_eq!(report.removed.len(), 1, "{report:?}");
}

#[test]
fn dangling_adoption_requires_the_flag_and_docker_listing() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image("parent:tag", dir.path());
    let container = fake.docker(&["create", "parent:tag"]);
    let child = fake.docker(&["commit", container.text().trim()]);
    let child_id = child.text().trim().to_owned();
    assert_eq!(fake.docker(&["rm", container.text().trim()]).code, 0);
    let parent = fake.untagged_image("parent:tag", &[]);
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.local_host = Some("local".into());
    let mut request = Request::new("images-adopt-host");
    request.host = Some("local".into());
    request.min_age_s = Some(0);
    request.image_ids = Some(vec![child_id.clone()]);
    let without = coordinator
        .handle(&request, u64::MAX)
        .unwrap()
        .adopt_report
        .unwrap();
    assert_eq!(without.removed, Vec::<String>::new());
    request.dangling = true;
    let with = coordinator
        .handle(&request, u64::MAX)
        .unwrap()
        .adopt_report
        .unwrap();
    assert_eq!(with.removed, [child_id]);
    assert_eq!(fake.docker(&["image", "rm", &parent]).code, 0);
}
