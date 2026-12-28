struct AdoptionFake {
    calls: Arc<Mutex<Vec<Vec<String>>>>,
    old: bool,
}

impl RunnerClient for AdoptionFake {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        if request.verb == "runner-images-inventory" {
            return ImagesFake {
                host: "1",
                fail: false,
                old: false,
            }
            .call(request);
        }
        if self.old {
            return crate::runner_transport::runner_result(
                &request.verb,
                RunnerReply {
                    error: Some("unknown runner verb runner-adopt-unlabelled-host".into()),
                    ..RunnerReply::default()
                },
            );
        }
        anyhow::ensure!(
            request.verb == "runner-adopt-unlabelled-host"
                && request.expected_host.as_deref() == Some("1"),
            "unexpected verb or host"
        );
        self.calls
            .lock()
            .map_err(|error| anyhow::anyhow!("{error}"))?
            .push(request.image_ids.clone());
        Ok(RunnerReply {
            host: Some("1".into()),
            adopt_report: Some(wrq_runner::AdoptReport {
                removed: request.image_ids.clone(),
                ..Default::default()
            }),
            ..RunnerReply::default()
        })
    }
}

#[test]
fn adoption_goes_to_the_runner_that_listed_the_ids() {
    let _fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64", "linux/arm64"]);
    let calls = Arc::new(Mutex::new(Vec::new()));
    rig.coordinator.runners.insert(
        "1".into(),
        Arc::new(AdoptionFake {
            calls: calls.clone(),
            old: false,
        }),
    );
    let mut request = crate::Request::new("images-inventory");
    request.host = Some("1".into());
    let preview = rig
        .coordinator
        .handle(&request, 0)
        .unwrap()
        .adoption_preview
        .unwrap();
    request.verb = "images-adopt-host".into();
    request.host = preview.host;
    request.image_ids = Some(preview.images.into_iter().map(|image| image.id).collect());
    let report = rig
        .coordinator
        .handle(&request, 0)
        .unwrap()
        .adopt_report
        .unwrap();
    assert_eq!(report.removed, ["selected"]);
    assert_eq!(*calls.lock().unwrap(), [vec!["selected".to_string()]]);
}

#[test]
fn pool_adoption_requires_a_host_and_reports_old_runner() {
    let _fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.coordinator.runners.insert(
        "0".into(),
        Arc::new(AdoptionFake {
            calls: Arc::default(),
            old: true,
        }),
    );
    let mut request = crate::Request::new("images-adopt-host");
    request.image_ids = Some(vec!["selected".into()]);
    assert!(rig
        .coordinator
        .handle(&request, 0)
        .unwrap_err()
        .to_string()
        .contains("preview has no host"));
    request.host = Some("0".into());
    let error = rig.coordinator.handle(&request, 0).unwrap_err().to_string();
    assert!(
        error.contains("unsupported") && error.contains("host 0"),
        "{error}"
    );
}
