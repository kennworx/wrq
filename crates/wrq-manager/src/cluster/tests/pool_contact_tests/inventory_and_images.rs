/// A runner that answers while `answering` is set and fails like a dead transport otherwise.
/// Attempts named in `ended` are reported passed and cleaned; every other one keeps running.
struct Fake {
    host: String,
    answering: Arc<AtomicBool>,
    ended: Arc<Mutex<BTreeSet<String>>>,
    started: Mutex<BTreeSet<String>>,
    verbs: Arc<Mutex<Vec<String>>>,
    placements: Option<PlacementCalls>,
}

type PlacementCalls = Arc<Mutex<Vec<(String, RunnerRequest)>>>;

impl RunnerClient for Fake {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        let call = format!("{} {}", self.host, request.verb);
        self.verbs.lock().expect("verbs lock").push(call);
        if !self.answering.load(Ordering::SeqCst) {
            bail!("runner transport: timed out");
        }
        if matches!(
            request.verb.as_str(),
            "runner-start" | "runner-fenced-start"
        ) {
            self.started.lock().unwrap().insert(request.id.clone());
        }
        if request.verb == "runner-images-release-known"
            && self.started.lock().unwrap().contains(&request.id)
            && !self.ended.lock().unwrap().contains(&request.id)
        {
            bail!("image reservation attempt has not settled");
        }
        let mut reply = RunnerReply {
            host: Some(self.host.clone()),
            version: wrq_core::PROTOCOL_VERSION,
            ..RunnerReply::default()
        };
        if let Some(calls) = &self.placements {
            match request.verb.as_str() {
                "runner-retain" => {
                    reply.coverage = Some(wrq_runner::Coverage {
                        instance: self.host.clone(),
                        number: self.started.lock().unwrap().len() as u64,
                    });
                }
                crate::runner_transport::MOVE_CPUSET => {
                    assert_eq!(request.expected_host.as_deref(), Some(self.host.as_str()));
                    assert_eq!(request.placement_move.as_ref().unwrap().instance, self.host);
                    assert!(self.started.lock().unwrap().contains(&request.id));
                    calls
                        .lock()
                        .unwrap()
                        .push((self.host.clone(), request.clone()));
                }
                "runner-start" | "runner-fenced-start" => {
                    calls
                        .lock()
                        .unwrap()
                        .push((self.host.clone(), request.clone()));
                }
                _ => {}
            }
        }
        if matches!(
            request.verb.as_str(),
            "runner-start" | "runner-fenced-start" | "runner-poll" | "runner-recover"
        ) {
            let mut attempt = crate::pool_service_tests::ended_attempt();
            attempt.id.clone_from(&request.id);
            attempt.host.clone_from(&self.host);
            if self.ended.lock().expect("ended lock").contains(&request.id) {
                attempt.cleaned = true;
            } else {
                attempt.phase = Phase::Running;
                attempt.outcome = None;
                attempt.ended_ms = None;
                attempt.cleaned = false;
            }
            reply.lent_create_settled = request.check_lent_create
                || (request.job.is_some() && request.expected_host.is_some());
            reply.attempt = Some(attempt);
        }
        Ok(reply)
    }
}

struct InventoryFake {
    host: &'static str,
    old: bool,
}

impl RunnerClient for InventoryFake {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        assert_eq!(request.verb, "runner-images-inventory");
        if self.old {
            return crate::runner_transport::runner_result(
                &request.verb,
                RunnerReply {
                    error: Some("unknown runner verb runner-images-inventory".into()),
                    ..RunnerReply::default()
                },
            );
        }
        Ok(RunnerReply {
            host: Some("1".into()),
            image_inventory: Some(serde_json::from_value(serde_json::json!({
                "images": [{"id": self.host, "size": 0, "created": null,
                    "repo_tags": ["wrq-example:latest"], "repo_digests": [], "labels": {"test": "value"}}],
                "used": [self.host], "dangling": [self.host], "now": 0
            }))?),
            ..RunnerReply::default()
        })
    }
}

#[test]
fn the_inventory_of_a_pool_comes_from_the_named_runner() {
    let mut rig = Rig::new(&["linux/amd64", "linux/arm64"]);
    rig.coordinator.runners.insert(
        "1".into(),
        Arc::new(InventoryFake {
            host: "selected",
            old: false,
        }),
    );
    let inventory = rig.coordinator.inventory_from_runner("1").unwrap();
    let images = inventory.images();
    assert_eq!(images[0].id, "selected");
    assert_eq!(images[0].names, ["wrq-example:latest"]);
    assert_eq!(images[0].labels["test"], "value");
    assert_eq!(images[0].age_ms, None);
    assert!(images[0].used && images[0].dangling);
}

#[test]
fn an_older_runner_is_reported_as_unsupported() {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.coordinator.runners.insert(
        "0".into(),
        Arc::new(InventoryFake {
            host: "0",
            old: true,
        }),
    );
    assert!(rig
        .coordinator
        .inventory_from_runner("0")
        .unwrap_err()
        .to_string()
        .contains("unsupported"));
}

struct ImagesFake {
    host: &'static str,
    fail: bool,
    old: bool,
}

impl RunnerClient for ImagesFake {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        if self.fail {
            bail!("connection lost");
        }
        if self.old {
            return crate::runner_transport::runner_result(
                &request.verb,
                RunnerReply {
                    error: Some(format!("unknown runner verb {}", request.verb)),
                    ..RunnerReply::default()
                },
            );
        }
        match request.verb.as_str() {
            "runner-images-inventory" => Ok(RunnerReply {
                host: Some(self.host.into()),
                image_inventory: Some(serde_json::from_value(serde_json::json!({
                    "images": [{"id": "selected", "size": 0, "created": "1970-01-01T00:00:01Z",
                        "repo_tags": ["wrq-example:latest"], "repo_digests": [], "labels": {}}],
                    "used": [], "dangling": [], "now": 100_000_000
                }))?),
                ..RunnerReply::default()
            }),
            "runner-images-plan" | "runner-images-base-plan" => Ok(RunnerReply {
                host: Some(self.host.into()),
                image_plan: Some(wrq_runner::ImagePrunePreview {
                    text: "selected plan".into(),
                    would_remove: 0,
                    keep: 1,
                    bytes: 0,
                }),
                ..RunnerReply::default()
            }),
            other => bail!("unexpected operation {other}"),
        }
    }
}

#[test]
fn the_preview_of_a_pool_comes_from_the_named_runner() {
    let fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64", "linux/arm64"]);
    rig.coordinator.runners.insert(
        "1".into(),
        Arc::new(ImagesFake {
            host: "1",
            fail: false,
            old: false,
        }),
    );
    let mut request = crate::Request::new("images-inventory");
    request.host = Some("1".into());
    let response = rig.coordinator.handle(&request, 0).unwrap();
    assert_eq!(response.host.as_deref(), Some("1"));
    assert!(response
        .image_inventory
        .unwrap()
        .contains("wrq-example:latest"));
    let preview = response.adoption_preview.unwrap();
    assert_eq!(preview.host.as_deref(), Some("1"));
    assert_eq!(preview.images.len(), 1);
    assert_eq!(preview.images[0].id, "selected");
    request.verb = "images-plan".into();
    let plan = rig
        .coordinator
        .handle(&request, 0)
        .unwrap()
        .image_plan
        .unwrap();
    assert_eq!(plan.text, "selected plan");
    request.verb = "images-base-plan".into();
    let response = crate::base_prune_tests::ask(&mut rig.coordinator, &request)
        .join()
        .unwrap();
    assert_eq!(response.image_plan.unwrap().text, "selected plan");
    request.verb = "images-base-prune".into();
    request.id = Some("prune".into());
    let response = crate::base_prune_tests::ask(&mut rig.coordinator, &request)
        .join()
        .unwrap();
    assert!(response
        .error
        .unwrap()
        .contains("fence directory unavailable"));
    assert_eq!(fake.calls(), Vec::<String>::new());
}
