struct WrongHostInventory;

impl RunnerClient for WrongHostInventory {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        let mut reply = ImagesFake {
            host: "1",
            fail: false,
            old: false,
        }
        .call(request)?;
        reply.host = Some("other".into());
        Ok(reply)
    }
}

struct UnidentifiedInventory;

impl RunnerClient for UnidentifiedInventory {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        let mut reply = ImagesFake {
            host: "1",
            fail: false,
            old: false,
        }
        .call(request)?;
        reply.host = None;
        Ok(reply)
    }
}

#[test]
fn pool_inventory_refuses_an_unidentified_runner() {
    let _fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64", "linux/arm64"]);
    rig.coordinator
        .runners
        .insert("1".into(), Arc::new(UnidentifiedInventory));
    let mut request = crate::Request::new("images-inventory");
    request.host = Some("1".into());
    let error = rig.coordinator.handle(&request, 0).unwrap_err().to_string();
    assert!(
        error.contains("unsupported") && error.contains("host"),
        "{error}"
    );
}

#[test]
fn pool_inventory_refuses_a_different_runner_host() {
    let _fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64", "linux/arm64"]);
    rig.coordinator
        .runners
        .insert("1".into(), Arc::new(WrongHostInventory));
    let mut request = crate::Request::new("images-inventory");
    request.host = Some("1".into());
    let error = rig.coordinator.handle(&request, 0).unwrap_err().to_string();
    assert!(error.contains("host") && error.contains("other"), "{error}");
}

struct EmptyImagesReply;

impl RunnerClient for EmptyImagesReply {
    fn call(&self, _request: &RunnerRequest) -> Result<RunnerReply> {
        Ok(RunnerReply {
            host: Some("0".into()),
            ..RunnerReply::default()
        })
    }
}

#[test]
fn pool_adoption_refuses_missing_ids_and_an_unsupported_reply() {
    let _fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.coordinator
        .runners
        .insert("0".into(), Arc::new(EmptyImagesReply));
    let mut request = crate::Request::new("images-adopt-host");
    request.host = Some("0".into());
    let error = rig.coordinator.handle(&request, 0).unwrap_err().to_string();
    assert!(
        error.contains("requires preview image identities"),
        "{error}"
    );
    request.image_ids = Some(vec![]);
    let error = rig.coordinator.handle(&request, 0).unwrap_err().to_string();
    assert!(
        error.contains("unsupported") && error.contains("host 0"),
        "{error}"
    );
    request.verb = "images-plan".into();
    let error = rig.coordinator.handle(&request, 0).unwrap_err().to_string();
    assert!(
        error.contains("unsupported") && error.contains("host 0"),
        "{error}"
    );
}

#[test]
fn a_pool_without_host_is_refused_with_the_host_names() {
    let _fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64", "linux/arm64"]);
    let error = rig
        .coordinator
        .handle(&crate::Request::new("images-inventory"), 0)
        .unwrap_err()
        .to_string();
    assert!(error.contains('0') && error.contains('1'), "{error}");
}

#[test]
fn an_unknown_pool_host_is_refused_with_the_host_names() {
    let _fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64", "linux/arm64"]);
    let mut request = crate::Request::new("images-inventory");
    request.host = Some("missing".into());
    let error = rig.coordinator.handle(&request, 0).unwrap_err().to_string();
    assert!(
        error.contains("missing") && error.contains('0') && error.contains('1'),
        "{error}"
    );
}

#[test]
fn a_single_host_pool_needs_no_host() {
    let _fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.coordinator.runners.insert(
        "0".into(),
        Arc::new(ImagesFake {
            host: "0",
            fail: false,
            old: false,
        }),
    );
    let reply = rig
        .coordinator
        .handle(&crate::Request::new("images-inventory"), 0)
        .unwrap();
    assert_eq!(reply.host.as_deref(), Some("0"));
}

#[test]
fn an_unknown_inventory_host_is_refused_with_the_host_names() {
    let rig = Rig::new(&["linux/amd64", "linux/arm64"]);
    let error = rig
        .coordinator
        .inventory_from_runner("absent")
        .unwrap_err()
        .to_string();
    assert!(error.contains('0') && error.contains('1'), "{error}");
}
