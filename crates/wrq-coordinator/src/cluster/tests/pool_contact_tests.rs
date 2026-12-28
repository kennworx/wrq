//! The host-contact state machine applied by the coordinator, against fake runners (no Docker).
use crate::{
    runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners},
    Coordinator, SqliteStore,
};
use anyhow::{bail, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use wrq_core::{HostState, JobContact, JobId};
use wrq_runner::{Outcome, Phase};

#[path = "elastic_spot_preemption_tests.rs"]
mod elastic_spot_preemption;
#[path = "pool_placement_lease_tests.rs"]
mod placement_lease;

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

#[test]
fn image_fence_pool_requires_deferred_opaque_intake() {
    struct NoFenceRpc;
    impl RunnerClient for NoFenceRpc {
        fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
            panic!("unexpected runner call: {}", request.verb)
        }
    }
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    rig.submit(container("other-host"));
    rig.step(1);
    assert_eq!(
        rig.coordinator.state.jobs["other-host"].host.as_deref(),
        Some("0")
    );
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", root.path());
    for host in ["0", "1"] {
        rig.coordinator
            .runners
            .insert(host.into(), Arc::new(NoFenceRpc));
    }
    let error = rig
        .coordinator
        .submit(&crate::fixtures::container_submission("late").unwrap(), 0)
        .unwrap_err();
    assert!(format!("{error:#}").contains("pool image intake requires a reservation"));
    assert!(!rig.coordinator.state.jobs.contains_key("late"));
    let mut clear = crate::Request::new(crate::base_prune::CLEAR_INTAKE_REQUEST);
    clear.host = Some("1".into());
    clear.id = Some("pool-token".into());
    let error = crate::base_prune_tests::ask(&mut rig.coordinator, &clear)
        .join()
        .unwrap()
        .error
        .unwrap();
    assert!(error.contains("other-host") && error.contains("across the pool"));
    rig.coordinator.save_when_due(true, 2).unwrap();
}

#[test]
fn base_image_prune_pool_lost_report_keeps_only_its_batch_fenced() {
    use crate::base_prune::{runner_operation, ACK, APPLY, CLEAR, SELECT};
    struct Pruner(Mutex<Vec<(String, String)>>);
    impl RunnerClient for Pruner {
        fn call(&self, op: &RunnerRequest) -> Result<RunnerReply> {
            assert_eq!(op.expected_host.as_deref(), Some("1"));
            self.0
                .lock()
                .unwrap()
                .push((op.verb.clone(), op.id.clone()));
            let mut reply = if op.verb == SELECT {
                RunnerReply {
                    image_ids: (if op.image_ids.is_empty() { 0..4 } else { 4..6 })
                        .map(|i| format!("localhost/checker:v{i}"))
                        .collect(),
                    ..RunnerReply::default()
                }
            } else {
                assert!(matches!(op.verb.as_str(), APPLY | ACK | CLEAR));
                if op.verb != CLEAR {
                    let range = if op.after == 1 { 0..4 } else { 4..6 };
                    assert_eq!(op.id, format!("prune-{}", op.after));
                    assert_eq!(
                        op.image_ids,
                        range
                            .map(|i| format!("localhost/checker:v{i}"))
                            .collect::<Vec<_>>()
                    );
                }
                let result = runner_operation(op, 0, &[])?;
                if op.verb == APPLY && op.after == 2 {
                    bail!("lost runner report");
                }
                result
            };
            reply.host = Some("1".into());
            Ok(reply)
        }
    }
    let _docker = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64", "linux/arm64"]);
    let engine = tempfile::tempdir_in("../../tmp").unwrap();
    let fresh = tempfile::tempdir_in("../../tmp").unwrap();
    let original = crate::fixtures::basic(fresh.path()).unwrap();
    let config = original.state.ledger.config().clone();
    drop(original);
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", engine.path());
    let runner = Arc::new(Pruner(Mutex::new(Vec::new())));
    rig.coordinator.runners.insert("1".into(), runner.clone());
    let mut request = crate::Request::new("images-base-prune");
    request.host = Some("1".into());
    request.id = Some("prune".into());
    let partial = crate::base_prune_tests::ask(&mut rig.coordinator, &request)
        .join()
        .unwrap();
    assert_ne!(partial.code, 0);
    let report = partial.image_plan.unwrap();
    assert!(report.text.contains("skipped localhost/checker:v0"));
    assert!(!report.text.contains("skipped localhost/checker:v4"));
    let error = partial.error.unwrap();
    assert!(
        error.contains("prune-2") && error.contains("lost runner report"),
        "{error}"
    );
    assert_eq!(
        runner
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(verb, _)| verb.as_str())
            .collect::<Vec<_>>(),
        [SELECT, APPLY, ACK, SELECT, APPLY]
    );
    for (id, state) in [("prune-1", "released"), ("prune-2", "ambiguous")] {
        let bytes = std::fs::read(engine.path().join(format!("batch-{id}"))).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["state"],
            state
        );
    }
    let mut restarted = crate::Coordinator::open(
        crate::SqliteStore::open(&fresh.path().join("state.sqlite")).unwrap(),
        fresh.path().to_owned(),
        config,
        120_000,
    )
    .unwrap();
    let pin = crate::fixtures::container_submission("late-pin").unwrap();
    assert!(restarted
        .submit(&pin, 1)
        .unwrap_err()
        .to_string()
        .contains("fence"));
    request.verb = "images-base-clear".into();
    request.id = Some("prune-2".into());
    assert!(crate::base_prune_tests::ask(&mut rig.coordinator, &request)
        .join()
        .unwrap()
        .image_plan
        .is_some());
    restarted.submit(&pin, 2).unwrap();
}

#[test]
fn pool_image_runner_errors_name_the_host_and_report_unsupported() {
    let _fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64", "linux/arm64"]);
    for (old, expected) in [(false, "connection lost"), (true, "unsupported")] {
        rig.coordinator.runners.insert(
            "1".into(),
            Arc::new(ImagesFake {
                host: "1",
                fail: !old,
                old,
            }),
        );
        for verb in ["images-plan", "images-inventory"] {
            let mut request = crate::Request::new(verb);
            request.host = Some("1".into());
            let error = rig.coordinator.handle(&request, 0).unwrap_err().to_string();
            assert!(error.contains('1') && error.contains(expected), "{error}");
        }
    }
}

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

struct Rig {
    coordinator: Coordinator<SqliteStore>,
    remotes: Runners,
    tasks: crate::pool_service::Tasks,
    answering: BTreeMap<String, Arc<AtomicBool>>,
    ended: Arc<Mutex<BTreeSet<String>>>,
    verbs: Arc<Mutex<Vec<String>>>,
    root: tempfile::TempDir,
}

impl Rig {
    /// A pool of one host per platform, named "0", "1", ..., all answering.
    fn new(platforms: &[&str]) -> Self {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let pool = crate::pool_config_tests::pool(platforms);
        Self::open(root, pool, None)
    }

    fn lending(placements: Option<PlacementCalls>) -> Self {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let config = "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n[tla]\ntlx_rev='abc'\n";
        fs::write(
            root.path().join("a.toml"),
            format!("lend_tla_as_pool=true\n{config}"),
        )
        .unwrap();
        fs::write(root.path().join("b.toml"), config).unwrap();
        let path = root.path().join("pool.toml");
        let entry = |name, config| {
            format!("[[hosts]]\nname='{name}'\ncontext='fake-{name}'\nplatform='linux/amd64'\nkinds=['container','tla','quint']\nconfig='{config}.toml'\n")
        };
        fs::write(&path, entry("0", "a") + &entry("1", "b")).unwrap();
        let pool = crate::load_pool(&path).unwrap();
        Self::open(root, pool, placements)
    }

    fn open(
        root: tempfile::TempDir,
        pool: wrq_core::Pool,
        placements: Option<PlacementCalls>,
    ) -> Self {
        let mut coordinator = Coordinator::open_pool(
            SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            pool,
            120_000,
        )
        .unwrap();
        coordinator.start_contact_clocks(0);
        let ended = Arc::new(Mutex::new(BTreeSet::new()));
        let verbs = Arc::new(Mutex::new(Vec::new()));
        let mut remotes = Runners::new();
        let mut answering = BTreeMap::new();
        for name in coordinator.state.pool.as_ref().unwrap().hosts.keys() {
            let flag = Arc::new(AtomicBool::new(true));
            answering.insert(name.clone(), flag.clone());
            let fake = Fake {
                host: name.clone(),
                answering: flag,
                ended: ended.clone(),
                started: Mutex::default(),
                verbs: verbs.clone(),
                placements: placements.clone(),
            };
            remotes.insert(name.clone(), Arc::new(fake) as Arc<dyn RunnerClient>);
        }
        Self {
            coordinator,
            remotes,
            tasks: BTreeMap::new(),
            answering,
            ended,
            verbs,
            root,
        }
    }

    fn submit(&mut self, submission: crate::Submission) {
        let mut request = crate::Request::new("submit");
        request.submission = Some(submission);
        self.coordinator.handle(&request, 0).unwrap();
    }

    /// Wait for every runner call in flight and count each as seen at `now_ms`, as the service
    /// does within a tenth of a second of the call.
    fn settle(&mut self, now_ms: u64) {
        for (id, task) in std::mem::take(&mut self.tasks) {
            let result = task.join().unwrap();
            crate::pool_service::settle_task(&mut self.coordinator, &id, result, now_ms).unwrap();
        }
    }

    /// One pass of the service loop at `now_ms`: the inventory calls, then the tick.
    fn step(&mut self, now_ms: u64) {
        crate::pool_service::refresh(&mut self.coordinator, &self.remotes, &mut self.tasks)
            .unwrap();
        self.settle(now_ms);
        crate::pool_service::tick(
            &mut self.coordinator,
            &self.remotes,
            &mut self.tasks,
            now_ms,
        )
        .unwrap();
        self.settle(now_ms);
        if self.coordinator.state.jobs.values().any(|job| {
            job.placement_lease.is_none()
                && job
                    .placement_preparation
                    .as_ref()
                    .is_some_and(|pending| pending.ready)
        }) {
            crate::pool_service::tick(
                &mut self.coordinator,
                &self.remotes,
                &mut self.tasks,
                now_ms,
            )
            .unwrap();
            self.settle(now_ms);
        }
    }

    fn silence(&self, host: &str) {
        self.answering[host].store(false, Ordering::SeqCst);
    }

    fn answer(&self, host: &str) {
        self.answering[host].store(true, Ordering::SeqCst);
    }

    fn pool(&self) -> &wrq_core::Pool {
        self.coordinator.state.pool.as_ref().unwrap()
    }

    fn job(&self, id: &str) -> &crate::Job {
        &self.coordinator.state.jobs[id]
    }

    fn called(&self, call: &str) -> bool {
        self.verbs.lock().unwrap().iter().any(|seen| seen == call)
    }
}

fn container(id: &str) -> crate::Submission {
    let mut submission = crate::coordinator_tests::submission();
    submission.id = id.into();
    submission.lease = None;
    // The one general CPU fills the host for container jobs.
    submission
}

#[test]
fn pool_places_on_two_runners_and_survives_coordinator_restart() {
    let platforms = ["linux/amd64", "linux/amd64"];
    let mut rig = Rig::new(&platforms);
    for (id, now) in [("first", 1), ("second", 2)] {
        let mut submission = container(id);
        submission.job_file.push_str("\nplatforms=['linux/amd64']");
        rig.submit(submission);
        rig.step(now);
        assert_eq!(rig.job(id).phase, Phase::Running);
        assert!(rig.job(id).cpu_ids.is_empty());
        let admitted = rig.job(id).admitted.as_ref().unwrap();
        assert_eq!(admitted.pool_size, Some(1));
        assert!(rig.job(id).attempt.is_some());
    }
    let first = rig.job("first").host.clone().unwrap();
    let second = rig.job("second").host.clone().unwrap();
    assert_ne!(first, second);
    rig.coordinator.save_when_due(true, 3).unwrap();

    let Rig {
        coordinator,
        remotes,
        ended,
        verbs,
        root,
        ..
    } = rig;
    drop(coordinator);
    verbs.lock().unwrap().clear();
    // The second job ends while the coordinator is down; the first is still running.
    ended.lock().unwrap().insert("second".into());
    // Run real startup, then drain its in-flight calls on stop, without a periodic
    // poll that could mask missing startup recovery.
    crate::pool_service::serve_inner(
        root.path(),
        crate::pool_config_tests::pool(&platforms),
        120_000,
        crate::ArchiveLimits::default(),
        &AtomicBool::new(true),
        None,
        &remotes,
        None,
    )
    .unwrap();
    let mut calls = verbs.lock().unwrap().clone();
    calls.sort();
    let mut expected = [
        format!("{first} runner-recover"),
        format!("{second} runner-recover"),
    ];
    expected.sort();
    assert_eq!(
        calls, expected,
        "recover each attempt without another start"
    );
    use crate::Store as _;
    let saved = SqliteStore::open(&root.path().join("state.sqlite"))
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert_eq!(saved.jobs["first"].host.as_deref(), Some(first.as_str()));
    assert_eq!(saved.jobs["first"].phase, Phase::Running);
    assert_eq!(saved.jobs["second"].host.as_deref(), Some(second.as_str()));
    assert_eq!(saved.jobs["second"].outcome, Some(Outcome::Passed));
}

#[test]
fn pool_accept_exclusion_is_visible_in_status() {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    let mut pool = serde_json::to_value(rig.pool()).unwrap();
    pool["hosts"]["0"]["accept"] = serde_json::json!({"projects": ["other"]});
    pool["hosts"]["1"]["accept"] = serde_json::json!({"jobs": ["other"]});
    rig.coordinator.state.pool = Some(serde_json::from_value(pool).unwrap());
    rig.submit(container("job-1"));
    rig.step(1);
    let reply = rig
        .coordinator
        .handle(&crate::Request::new("status"), 1)
        .unwrap();
    assert_eq!(reply.jobs[0].phase, Phase::Queued);
    assert_eq!(
        reply.jobs[0]
            .progress
            .as_ref()
            .unwrap()
            .waiting_for
            .as_deref(),
        Some("not accepted by accept.projects on 0; not accepted by accept.jobs on 1")
    );
    rig.coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("1")
        .unwrap()
        .accept = None;
    rig.step(2);
    assert_eq!(rig.job("job-1").host.as_deref(), Some("1"));
}

#[test]
fn restored_repository_refusal_names_only_an_established_legacy_forge() {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("job-1"));
    let state = &mut rig.coordinator.state;
    state.jobs.get_mut("job-1").unwrap().forgejo = Some(crate::http_tests::forgejo_source());
    let id = JobId::new("job-1");
    let pool = state.pool.as_mut().unwrap();
    pool.restore_ci(&id);
    pool.hosts.get_mut("0").unwrap().accept = Some(wrq_core::PoolAccept {
        repositories: Some(vec!["other/project".into()]),
        ..Default::default()
    });
    for (legacy, expected) in [
        (
            crate::forge_adapter::LegacyCi::Named("internal".into()),
            "not accepted by accept.repositories (forge \"internal\", repository \"sergey/ruex\")",
        ),
        (
            crate::forge_adapter::LegacyCi::Disabled,
            "not accepted by accept.repositories",
        ),
    ] {
        state.legacy_ci = legacy;
        state.restore_waiting_metadata();
        assert_eq!(
            state
                .pool
                .as_ref()
                .unwrap()
                .waiting_reason("0", &id)
                .as_deref(),
            Some(expected)
        );
        assert!(state.jobs["job-1"]
            .forgejo
            .as_ref()
            .unwrap()
            .forge_name
            .is_none());
    }
}

#[test]
fn restart_releases_image_pin_when_host_accept_policy_changes() {
    let platforms = ["linux/amd64", "linux/amd64"];
    let mut rig = Rig::new(&platforms);
    rig.step(0);
    rig.submit(container("job-1"));
    let id = JobId::new("job-1");
    let pool = rig.coordinator.state.pool.as_mut().unwrap();
    assert!(pool.admit_selected(|_, _| false).is_none());
    assert_eq!(pool.pinned_host(&id), None);
    rig.coordinator.save_when_due(true, 1).unwrap();

    let mut pool = crate::pool_config_tests::pool(&platforms);
    pool.hosts.get_mut("0").unwrap().accept = Some(wrq_core::PoolAccept {
        projects: Some(vec!["other".into()]),
        ..Default::default()
    });
    let root = rig.root.path();
    rig.coordinator = Coordinator::open_pool(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        pool,
        120_000,
    )
    .unwrap();
    rig.step(2);
    assert_eq!(rig.pool().host_state("0"), Some(HostState::Up));
    assert_eq!(rig.pool().host_state("1"), Some(HostState::Up));
    assert_eq!(rig.job("job-1").host.as_deref(), Some("1"));
    assert_eq!(rig.job("job-1").phase, Phase::Running);
}

#[test]
fn status_and_ls_report_the_assigned_hosts_current_state() {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("job-1"));
    rig.step(0);
    for (time, expected) in [(0, "up"), (31_000, "silent"), (151_000, "down")] {
        if time > 0 {
            rig.silence("0");
            rig.step(time);
        }
        for verb in ["status", "ls"] {
            let reply = rig
                .coordinator
                .handle(&crate::Request::new(verb), time)
                .unwrap();
            assert_eq!(reply.jobs[0].host.as_deref(), Some("0"));
            assert_eq!(reply.jobs[0].host_state.as_deref(), Some(expected));
        }
    }
}

#[test]
fn a_silent_host_is_marked_down_and_stops_receiving_jobs() {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    rig.step(0);
    assert_eq!(rig.pool().host_state("0"), Some(HostState::Up));
    assert!(rig.pool().hosts["0"].available);
    rig.silence("0");
    rig.step(31_000);
    assert_eq!(
        rig.pool().host_state("0"),
        Some(HostState::Silent { since_ms: 30_000 })
    );
    rig.step(151_000);
    assert_eq!(
        rig.pool().host_state("0"),
        Some(HostState::Down { since_ms: 30_000 })
    );
    assert!(!rig.pool().hosts["0"].available);
    assert_eq!(rig.pool().host_state("1"), Some(HostState::Up));
    // Host 0 would win a tie between two idle hosts; down, it gets nothing.
    rig.submit(container("job-1"));
    rig.step(152_000);
    assert_eq!(rig.job("job-1").host.as_deref(), Some("1"));
    assert_eq!(rig.job("job-1").phase, Phase::Running);
}

#[test]
fn queued_jobs_on_a_down_host_are_placed_elsewhere() {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    rig.submit(container("on-zero"));
    rig.submit(container("on-one"));
    rig.step(0);
    assert_eq!(rig.job("on-zero").host.as_deref(), Some("0"));
    assert_eq!(rig.job("on-one").host.as_deref(), Some("1"));
    // Both hosts are full (one general CPU each), so a third job waits in the queue.
    rig.submit(container("queued"));
    rig.step(1_000);
    assert_eq!(rig.job("queued").phase, Phase::Queued);
    rig.silence("0");
    rig.step(151_000);
    assert_eq!(
        rig.pool().host_state("0").map(HostState::name),
        Some("down")
    );
    assert_eq!(rig.job("queued").phase, Phase::Queued);
    // Host 1 frees up: the queued job goes there, not to the down host 0.
    rig.ended.lock().unwrap().insert("on-one".into());
    rig.step(152_000);
    rig.step(153_000);
    assert_eq!(rig.job("on-one").phase, Phase::Ended);
    assert_eq!(rig.job("queued").host.as_deref(), Some("1"));
    assert_eq!(rig.job("queued").phase, Phase::Running);
}

#[test]
fn pool_intake_exec_waits_for_the_eligible_runner_without_blocking_status() {
    use std::time::Duration;

    let mut rig = Rig::new(&["linux/amd64", "linux/arm64"]);
    let mount = tempfile::tempdir_in("../../tmp").unwrap();
    let eligible = |id| {
        let mut submission = container(id);
        submission.job_file.push_str("\nplatforms=['linux/amd64']");
        submission
    };
    let mut live = eligible("live");
    live.lease = Some("lease".into());
    rig.submit(live);
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", mount.path());
    let (entered, waiting) = std::sync::mpsc::sync_channel(1);
    let (resume, blocked) = std::sync::mpsc::sync_channel(0);
    let blocked = Mutex::new(blocked);
    rig.remotes.insert(
        "0".into(),
        Arc::new(Scripted(Box::new(move |request| {
            if request.verb == crate::runner_image_fence::RESERVE_BOUND {
                entered.send(()).unwrap();
                blocked
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap();
            }
            reply_of("0")
        }))),
    );
    rig.remotes.insert(
        "1".into(),
        Arc::new(Scripted(Box::new(|request| {
            panic!("ineligible host received {}", request.verb)
        }))),
    );
    rig.coordinator.runners.clone_from(&rig.remotes);
    let mut submit = crate::Request::new("submit");
    submit.submission = Some(eligible("pending"));
    let (_lock, listener, _) = crate::service::claim(rig.root.path()).unwrap();
    let acceptor =
        crate::service::SocketAcceptor::new(listener, 256 * 1024, Duration::from_secs(2));
    let root = rig.root.path().to_owned();
    let client = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        crate::proxy(
            &root,
            "submit",
            std::io::Cursor::new(serde_json::to_vec(&submit).unwrap()),
            &mut bytes,
        )
        .unwrap();
        serde_json::from_slice::<crate::Response>(&bytes).unwrap()
    });
    let (server, submit) = acceptor
        .receive
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    crate::pool_service::respond_socket(
        &mut rig.coordinator,
        &rig.remotes,
        server,
        &submit,
        &crate::http::ListSnapshots::shared("0"),
    );
    assert!(rig.coordinator.state.jobs.get("pending").is_none());
    assert!(!client.is_finished());
    let started = std::time::Instant::now();
    while waiting.try_recv().is_err() {
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "runner did not reserve"
        );
        rig.coordinator
            .advance_pool_intake(&rig.remotes, 1)
            .unwrap();
        std::thread::yield_now();
    }
    rig.coordinator
        .handle(&crate::Request::new("status"), 2)
        .unwrap();
    let mut wait = crate::Request::new("wait");
    wait.id = Some("live".into());
    wait.lease = Some("lease".into());
    assert_eq!(
        rig.coordinator.handle(&wait, 2).unwrap().jobs[0].lease_until,
        120_002
    );
    resume.send(()).unwrap();
    while !rig.coordinator.state.jobs.contains_key("pending") {
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "reservation did not complete"
        );
        rig.coordinator
            .advance_pool_intake(&rig.remotes, 3)
            .unwrap();
        std::thread::yield_now();
    }
    let response = client.join().unwrap();
    assert!(response.error.is_none());
    assert_eq!(response.jobs[0].id, "pending");
}

#[test]
fn pool_intake_http_deadline_names_the_silent_host_and_release_keeps_retrying() {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    let mount = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", mount.path());
    let remote = rig.remotes["1"].clone();
    let answers = Arc::new(AtomicBool::new(false));
    let released = answers.clone();
    rig.remotes.insert(
        "1".into(),
        Arc::new(Scripted(Box::new(move |request| {
            let reply = remote.call(request)?;
            if matches!(
                request.verb.as_str(),
                crate::runner_image_fence::RESERVE_BOUND | crate::runner_image_fence::RELEASE_KNOWN
            ) && !released.load(Ordering::SeqCst)
            {
                bail!("runner transport: timed out");
            }
            Ok(reply)
        }))),
    );
    rig.coordinator.runners.clone_from(&rig.remotes);
    let http = &mut crate::http::HttpServer::bind("127.0.0.1:0", rig.root.path(), "0").unwrap();
    let mut submit = crate::Request::new("submit");
    submit.submission = Some(container("partial"));
    let address = http.address();
    let input = submit.submission.clone().unwrap();
    let client = std::thread::spawn(move || http_intake_refusal(&address, input));
    let start = std::time::Instant::now();
    while rig.coordinator.deferred_intake.is_none() {
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        http.poll(&mut rig.coordinator).unwrap();
        std::thread::yield_now();
    }
    let now = crate::service::now();
    let deadline = now + 600_000;
    let began = std::time::Instant::now();
    while !rig.called("0 runner-images-release-known") {
        assert!(began.elapsed() < std::time::Duration::from_secs(2));
        rig.step(now);
    }
    rig.step(now + 1_000);
    assert!(!client.is_finished());
    rig.step(deadline);
    let response = client.join().unwrap();
    assert_eq!(response.code, 75);
    assert!(response.error.unwrap().contains("release unconfirmed on 1"));
    assert!(!rig.coordinator.state.jobs.contains_key("partial"));
    let journal = rig.root.path().join("pool-image-intake.json");
    assert!(fs::read_to_string(&journal).unwrap().contains("partial"));
    rig.step(deadline + 1_000);
    assert!(rig.called("1 runner-images-release-known"));
    assert!(fs::read_to_string(&journal).unwrap().contains("partial"));
    let retry = http.enqueue_test_operation(Some(submit.clone()));
    http.poll(&mut rig.coordinator).unwrap();
    let Err(error) = retry.try_recv().unwrap() else {
        panic!("accepted retry before release proof")
    };
    assert!(error
        .to_string()
        .contains("previous image reservation still held"));

    answers.store(true, Ordering::SeqCst);
    rig.step(deadline + 2_000);
    assert_eq!(fs::read_to_string(&journal).unwrap(), "{}");
    let retry = http.enqueue_test_operation(Some(submit));
    http.poll(&mut rig.coordinator).unwrap();
    let started = std::time::Instant::now();
    let answer = loop {
        if let Ok(result) = retry.try_recv() {
            break result.unwrap();
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        rig.step(crate::service::now());
    };
    assert_eq!(answer.response.jobs[0].id, "partial");
    assert!(rig.coordinator.state.jobs.contains_key("partial"));
}

fn http_intake_refusal(address: &str, input: crate::Submission) -> crate::Response {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use wrq_api::client::wrq::client_submit;
    let request = client_submit::request(
        &format!("http://{address}"),
        &client_submit::Request {
            id: Some(input.id),
            project: Some(input.source.project),
            worktree: Some(input.source.worktree),
            name: Some(input.name),
            args: vec![],
            agent: None,
            branch: None,
            repository: None,
            owner: None,
            kind: None,
            configuration: None,
            size: None,
            identity: None,
            x_wrq_lease: None,
            x_wrq_lease_window_ms: None,
            x_wrq_rerun_on_loss: None,
            x_wrq_critical: None,
            x_wrq_no_cache: None,
            x_wrq_expect_source_sha256: None,
            body: client_submit::Form {
                job_file: input.job_file,
                archive: wrq_api::types::UploadFile {
                    filename: None,
                    content_type: Some("application/gzip".into()),
                    contents: STANDARD.decode(input.archive).unwrap().into(),
                },
            },
        },
    )
    .unwrap();
    let Err(ureq::Error::Status(status, response)) = ureq::post(&request.uri().to_string())
        .timeout(std::time::Duration::from_secs(3))
        .set(
            "Content-Type",
            request.headers()["content-type"].to_str().unwrap(),
        )
        .send_bytes(request.body())
    else {
        panic!("expected HTTP intake refusal")
    };
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut response.into_reader(), &mut bytes).unwrap();
    let stream: wrq_api::client::ByteStream = Box::pin(tokio_stream::iter([Ok(bytes.into())]));
    let response = axum::http::Response::builder()
        .status(status)
        .body(stream)
        .unwrap();
    let client = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let Err(wrq_api::client::Error::Unlisted { status, body }) =
        client.block_on(client_submit::response(response))
    else {
        panic!("expected a definite refusal body from the submit client");
    };
    assert_eq!(status, 409);
    serde_json::from_slice(&body).unwrap()
}

#[test]
fn pool_intake_save_failure_waits_for_release_proof() {
    let mut rig = Rig::new(&["linux/amd64"]);
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", rig.root.path());
    let release = Arc::new(AtomicBool::new(false));
    let allowed = release.clone();
    let remote = rig.remotes["0"].clone();
    rig.remotes.insert(
        "0".into(),
        Arc::new(Scripted(Box::new(move |request| {
            let answer = remote.call(request)?;
            anyhow::ensure!(
                request.verb != crate::runner_image_fence::RELEASE_KNOWN
                    || allowed.load(Ordering::SeqCst),
                "release not proved"
            );
            Ok(answer)
        }))),
    );
    rig.coordinator.runners.clone_from(&rig.remotes);
    let db = rusqlite::Connection::open(rig.root.path().join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_save BEFORE UPDATE ON state BEGIN SELECT RAISE(ABORT, 'failed enqueue'); END;").unwrap();
    let mut submit = crate::Request::new("submit");
    submit.submission = Some(container("rollback"));
    let http = &mut crate::http::HttpServer::bind("127.0.0.1:0", rig.root.path(), "0").unwrap();
    let reply = http.enqueue_test_operation(Some(submit));
    http.poll(&mut rig.coordinator).unwrap();
    let now = crate::service::now();
    let start = std::time::Instant::now();
    while !rig.called("0 runner-images-release-known") {
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        rig.step(now);
    }
    assert!(matches!(
        reply.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    assert!(!rig.coordinator.state.jobs.contains_key("rollback"));
    db.execute_batch("DROP TRIGGER fail_save").unwrap();
    release.store(true, Ordering::SeqCst);
    rig.step(now + 1_000);
    rig.step(now + 1_001);
    let Err(error) = reply.try_recv().unwrap() else {
        panic!("accepted rolled-back job")
    };
    assert!(error.is::<rusqlite::Error>());
}

#[test]
fn pool_fence_placement_skips_unreserved_hosts_before_pinning() {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    rig.submit(container("job-1"));
    fs::write(
        rig.coordinator.root.join("pool-image-intake.json"),
        r#"{"job-1":{"epochs":{"1":"epoch"}}}"#,
    )
    .unwrap();
    rig.coordinator.pool_fence =
        crate::pool_image_fence::PoolFence::load(&rig.coordinator.root).unwrap();
    rig.step(0);
    assert_eq!(rig.job("job-1").host.as_deref(), Some("1"));
    assert!(rig.called("1 runner-fenced-start"));
    assert!(!rig.called("0 runner-fenced-start"));
    assert!(!rig.called("0 runner-fenced-image-check"));
}

#[test]
fn pool_retries_an_orphaned_reservation_until_the_runner_confirms_release() {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    let load = crate::pool_image_fence::PoolFence::load;
    fs::write(
        rig.coordinator.root.join("pool-image-intake.json"),
        r#"{"orphan":{"epochs":{"0":"epoch","1":"other-epoch"}}}"#,
    )
    .unwrap();
    rig.coordinator.pool_fence = load(&rig.coordinator.root).unwrap();
    rig.silence("0");
    rig.step(1);
    assert!(rig.called("0 runner-images-release-known"));
    rig.step(600_001);
    let partial = load(&rig.coordinator.root).unwrap();
    assert_eq!(partial.token("orphan", "0"), Some("epoch"));
    assert_eq!(
        partial.token("orphan", "1"),
        None,
        "silent host cannot starve release on another host"
    );
    rig.coordinator.pool_fence = partial; // restart from the durable journal alone
    rig.answer("0");
    rig.step(605_001);
    assert_eq!(
        load(&rig.coordinator.root).unwrap().token("orphan", "0"),
        None
    );
}

#[test]
fn pool_restart_does_not_dispatch_an_unconfirmed_binding() {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("unknown"));
    fs::write(
        rig.coordinator.root.join("pool-image-intake.json"),
        r#"{"unknown":{"epochs":{"0":"epoch"},"unconfirmed":true}}"#,
    )
    .unwrap();
    rig.coordinator.pool_fence =
        crate::pool_image_fence::PoolFence::load(&rig.coordinator.root).unwrap();
    rig.step(0);
    assert_eq!(rig.job("unknown").phase, Phase::Queued);
    assert!(!rig.called("0 runner-fenced-start"));
}

#[test]
fn a_running_job_on_a_silent_host_is_lost_contact_then_host_lost_after_the_grace() {
    let mut rig = Rig::new(&["linux/amd64"]);
    fs::write(
        rig.coordinator.root.join("pool-image-intake.json"),
        r#"{"job-1":{"epochs":{"0":"epoch"}}}"#,
    )
    .unwrap();
    rig.coordinator.pool_fence =
        crate::pool_image_fence::PoolFence::load(&rig.coordinator.root).unwrap();
    rig.submit(container("job-1"));
    rig.step(0);
    assert_eq!(rig.job("job-1").phase, Phase::Running);
    assert_eq!(rig.job("job-1").contact, JobContact::Running);
    let tree = rig.job("job-1").tree.clone();
    assert!(tree.is_dir(), "a running job keeps its input");
    rig.silence("0");
    rig.step(31_000);
    assert_eq!(
        rig.job("job-1").contact,
        JobContact::LostContact { since_ms: 30_000 }
    );
    assert_eq!(rig.job("job-1").grace_left_secs, Some(599));
    assert_eq!(
        rig.job("job-1").phase,
        Phase::Running,
        "the job is kept, not killed"
    );
    rig.coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .attempt
        .as_mut()
        .unwrap()
        .scratch_dir = Some("/srv/ci/scratch/instance/project/job".into());
    assert!(rig
        .job("job-1")
        .attempt
        .as_ref()
        .unwrap()
        .scratch_dir
        .is_some());
    rig.step(330_000);
    assert_eq!(rig.job("job-1").grace_left_secs, Some(300));
    assert_eq!(rig.job("job-1").phase, Phase::Running);
    rig.step(630_000);
    let job = rig.job("job-1");
    assert_eq!(job.phase, Phase::Ended);
    assert_eq!(job.contact, JobContact::HostLost);
    assert!(job.attempt.as_ref().unwrap().scratch_dir.is_none());
    assert!(serde_json::to_value(job).unwrap()["attempt"]
        .get("scratch_dir")
        .is_none());
    assert_eq!(job.ended_ms, Some(630_000));
    assert_eq!(
        rig.coordinator.pool_fence.token("job-1", "0"),
        Some("epoch")
    );
    assert_eq!(job.grace_left_secs, None);
    assert!(
        tree.exists(),
        "recent input survives even when a lost job ends"
    );
    let Some(Outcome::Error(message)) = &job.outcome else {
        panic!("expected error: host lost, got {:?}", job.outcome);
    };
    assert!(message.contains("host lost") && message.contains("resubmit"));
    assert_eq!(
        rig.pool().hosts["0"].ledger.running()[0].id,
        JobId::new("job-1")
    );
    // The host's late answer cannot bring the job back, and wrq never starts it again.
    rig.answer("0");
    let late = rig.remotes["0"].call(&RunnerRequest::new("runner-poll", "job-1"));
    assert_eq!(
        late.as_ref().unwrap().attempt.as_ref().unwrap().phase,
        Phase::Running
    );
    crate::pool_service::settle_task(&mut rig.coordinator, "job-1", late, 640_000).unwrap();
    rig.step(640_000);
    assert_eq!(rig.job("job-1").phase, Phase::Ended);
    assert!(matches!(rig.job("job-1").outcome, Some(Outcome::Error(_))));
    assert!(!rig.called("0 runner-cancel"));
    rig.coordinator.state.jobs.remove("job-1");
    rig.coordinator.save_when_due(true, 640_001).unwrap();
    let pool = rig.pool().clone();
    let root = rig.coordinator.root.clone();
    let reopened = Coordinator::open_pool(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root,
        pool,
        120_000,
    )
    .unwrap();
    assert!(!reopened.state.jobs.contains_key("job-1"));
    assert_eq!(reopened.pool_fence.token("job-1", "0"), Some("epoch"));
    assert_eq!(reopened.pool_fence.token("job-1", "1"), None);
    assert_eq!(
        rig.verbs
            .lock()
            .unwrap()
            .iter()
            .filter(|call| *call == "0 runner-fenced-start")
            .count(),
        1
    );
}

#[test]
fn configured_pool_lending_and_reclaim_stay_on_the_placed_host() {
    let placements = PlacementCalls::default();
    let mut rig = Rig::lending(Some(placements.clone()));
    for (id, host, now) in [("fill-a", "0", 1), ("fill-b", "1", 2), ("borrower", "0", 3)] {
        rig.submit(container(id));
        rig.step(now);
        assert_eq!(rig.job(id).host.as_deref(), Some(host));
    }
    {
        let calls = placements.lock().unwrap();
        let (host, start) = &calls[2];
        let share = start
            .admission
            .as_ref()
            .unwrap()
            .tests_pool
            .as_ref()
            .unwrap();
        assert_eq!(
            (
                host.as_str(),
                start.id.as_str(),
                share.ids.as_slice(),
                share.lent
            ),
            ("0", "borrower", &[0][..], true)
        );
    }
    rig.submit(container("cannot-borrow"));
    rig.step(4);
    assert_eq!(
        rig.job("cannot-borrow").phase,
        Phase::Queued,
        "the full host with lending off cannot lend its idle TLA CPU"
    );

    let model_b = crate::coordinator_tests::tla_submission();
    let b_id = model_b.id.clone();
    rig.submit(model_b);
    rig.step(5);
    assert_eq!(rig.job(&b_id).host.as_deref(), Some("1"));
    assert_eq!(rig.job(&b_id).cpu_ids, [0]);
    assert_eq!(
        placements.lock().unwrap().len(),
        4,
        "host B starts without moving the borrower on A"
    );

    let model_a = crate::coordinator_tests::quint_submission();
    let a_id = model_a.id.clone();
    rig.submit(model_a);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    for now in 6.. {
        rig.step(now);
        if rig.job(&a_id).attempt.is_some() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "host A did not complete reclaim"
        );
        std::thread::yield_now();
    }
    let calls = placements.lock().unwrap();
    let [_, _, _, _, (move_host, moved), (start_host, started)] = calls.as_slice() else {
        panic!("expected one reclaim before the last start");
    };
    assert_eq!(
        (move_host.as_str(), moved.verb.as_str(), moved.id.as_str()),
        ("0", crate::runner_transport::MOVE_CPUSET, "borrower")
    );
    let target = moved.placement_move.as_ref().unwrap();
    assert_eq!(target.cpus, [1]);
    assert!(!target.lent);
    assert_eq!(
        (start_host.as_str(), started.id.as_str()),
        ("0", a_id.as_str())
    );
    assert_eq!(started.admission.as_ref().unwrap().cpus, [0]);
    assert_eq!(rig.job("borrower").phase, Phase::Running);
}

struct LostReclaimReply(Arc<dyn RunnerClient>);

impl RunnerClient for LostReclaimReply {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        let reply = self.0.call(request)?;
        if request.verb == crate::runner_transport::MOVE_CPUSET {
            bail!("runner received reclaim but its reply was lost");
        }
        Ok(reply)
    }
}

#[test]
fn pool_reclaim_ambiguity_survives_restart_and_host_loss() {
    let moves = PlacementCalls::default();
    let mut rig = Rig::lending(Some(moves.clone()));
    let move_received = || {
        moves.lock().unwrap().iter().any(|(host, request)| {
            host == "0" && request.verb == crate::runner_transport::MOVE_CPUSET
        })
    };
    rig.silence("1");
    rig.step(30_000);
    rig.submit(container("fill"));
    rig.step(30_001);
    rig.submit(container("borrower"));
    rig.step(30_002);
    let borrower = JobId::new("borrower");
    let needs_confirmation = |rig: &Rig| {
        rig.pool().hosts["0"]
            .ledger
            .clone()
            .confirm_pool_start(&borrower, 30_002)
    };
    assert_eq!(rig.job("borrower").host.as_deref(), Some("0"));
    assert!(!needs_confirmation(&rig), "borrower started on lent CPUs");

    let remote = rig.remotes["0"].clone();
    rig.remotes
        .insert("0".into(), Arc::new(LostReclaimReply(remote)));
    let model = crate::coordinator_tests::tla_submission();
    let model_id = model.id.clone();
    rig.submit(model);
    let db = rusqlite::Connection::open(rig.root.path().join("state.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse_reclaim BEFORE UPDATE ON state
         BEGIN SELECT RAISE(ABORT, 'reclaim save refused'); END;",
    )
    .unwrap();
    let error =
        crate::pool_service::tick(&mut rig.coordinator, &rig.remotes, &mut rig.tasks, 30_003)
            .unwrap_err();
    assert!(format!("{error:#}").contains("reclaim save refused"));
    assert!(
        needs_confirmation(&rig),
        "the rejected save contained the reclaim marker"
    );
    // A snapshot of the log alone could miss a spawned move thread that has not run yet.
    rig.coordinator.pool_reclaims.join_all();
    assert!(!move_received(), "a reclaim RPC escaped a failed save");

    db.execute_batch("DROP TRIGGER refuse_reclaim").unwrap();
    rig.step(30_004);
    rig.coordinator.pool_reclaims.join_all();
    assert!(
        move_received(),
        "the reclaim was sent after the retry committed"
    );
    assert_eq!(rig.job(&model_id).phase, Phase::Queued);
    assert!(
        needs_confirmation(&rig),
        "in-memory ledger recorded ambiguity"
    );

    // Reopen without flushing the old coordinator or receiving move confirmation.
    let root = rig.root.path();
    rig.coordinator = Coordinator::open_pool(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::load_pool(&root.join("pool.toml")).unwrap(),
        120_000,
    )
    .unwrap();
    assert!(
        needs_confirmation(&rig),
        "the borrower may be on tests CPUs after reopen"
    );
    rig.coordinator.start_contact_clocks(31_000);
    rig.silence("0");
    rig.step(62_000);
    rig.step(662_000);
    assert_eq!(rig.job("borrower").contact, JobContact::HostLost);
    let reserved = |rig: &Rig| {
        rig.pool().hosts["0"]
            .ledger
            .running()
            .iter()
            .any(|job| job.id == borrower && job.cpus.contains(&0) && job.tests_pool.is_none())
    };
    assert!(reserved(&rig), "reclaim did not release the lent CPUs");
    rig.answer("0");
    rig.step(663_000);
    assert!(reserved(&rig), "an answer is not cleanup proof");
    assert_eq!(rig.job(&model_id).phase, Phase::Queued);
    rig.ended.lock().unwrap().insert("borrower".into());
    rig.step(664_000);
    assert!(!reserved(&rig), "the owning runner proved cleanup");
}

#[test]
fn pool_lent_cpus_stay_reserved_after_host_loss_until_runner_proof() {
    let mut rig = Rig::lending(None);
    let pool = rig.coordinator.state.pool.as_mut().unwrap();
    // Make host 0 the only eligible host for containers, not for models.
    pool.hosts
        .get_mut("1")
        .unwrap()
        .kinds
        .retain(|kind| *kind != wrq_core::JobKind::Container);
    rig.submit(container("fill"));
    rig.step(1);
    rig.submit(container("borrower"));
    rig.step(2);
    assert_eq!(rig.job("borrower").phase, Phase::Running);
    assert_eq!(rig.job("borrower").host.as_deref(), Some("0"));
    let borrower = JobId::new("borrower");
    let on_loan = |rig: &Rig| {
        rig.pool().hosts["0"].ledger.running().iter().any(|job| {
            job.id == borrower && job.tests_pool.as_ref().is_some_and(|share| share.lent)
        })
    };
    let reserved = |rig: &Rig| {
        rig.pool().hosts["0"]
            .ledger
            .running()
            .iter()
            .any(|job| job.id == borrower && job.cpus == [0] && job.tests_pool.is_none())
    };
    assert!(on_loan(&rig));
    rig.silence("0");
    rig.step(31_000);
    assert!(on_loan(&rig), "silence is not cleanup proof");
    rig.step(631_000);
    assert_eq!(rig.job("borrower").contact, JobContact::HostLost);
    assert_eq!(rig.job("borrower").phase, Phase::Ended);
    assert!(reserved(&rig), "grace expiry is not cleanup proof");
    assert_eq!(
        rig.job("borrower").fault.as_deref(),
        Some("host lost: waiting for the runner's cleanup proof")
    );
    assert_eq!(
        rig.coordinator.state.forget_ended_beyond(0, None),
        0,
        "both jobs still hold capacity"
    );
    let outcome = rig.job("borrower").outcome.clone();

    let root = rig.root.path();
    let path = root.join("state.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    let schema: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert!(
        schema > 5,
        "schema-5 readers cannot preserve the hold identity"
    );
    rig.coordinator = Coordinator::open_pool(
        SqliteStore::open(&path).unwrap(),
        root.into(),
        rig.pool().clone(),
        120_000,
    )
    .unwrap();
    rig.coordinator.start_contact_clocks(631_001);
    assert!(reserved(&rig));
    assert!(crate::pool_service::runner_live_attempts(&rig.coordinator, "0").contains("borrower"));
    assert!(!crate::pool_service::retired_attempts(&rig.coordinator, "0").contains("borrower"));
    assert!(
        crate::pool_service::runner_checkpoint_refs(&rig.coordinator, "0").contains("borrower")
    );

    rig.answer("0");
    rig.step(632_000);
    assert!(reserved(&rig));
    assert!(rig
        .job("borrower")
        .fault
        .as_deref()
        .unwrap()
        .contains("still running"));
    assert!(rig.called("0 runner-recover"));
    assert!(!rig.called("0 runner-move-cpuset"));
    reject_unproven_host_loss_replies(&mut rig);
    assert!(reserved(&rig));

    // The same CPU number on host 1 is usable, but on host 0 it still cannot be lent.
    let model = crate::coordinator_tests::tla_submission();
    let model_id = model.id.clone();
    rig.submit(model);
    rig.submit(container("replacement-fill"));
    rig.step(633_000);
    assert_eq!(rig.job(&model_id).host.as_deref(), Some("1"));
    assert_eq!(rig.job(&model_id).cpu_ids, [0]);
    assert_eq!(rig.job("replacement-fill").phase, Phase::Queued);
    assert!(!rig.pool().hosts["0"].available);
    rig.ended.lock().unwrap().insert("fill".into());
    rig.step(633_500);
    rig.submit(container("replacement-borrower"));
    rig.step(634_000);
    assert_eq!(rig.job("replacement-fill").host.as_deref(), Some("0"));
    assert_eq!(rig.job("replacement-borrower").phase, Phase::Queued);

    rig.ended.lock().unwrap().insert("borrower".into());
    rig.step(635_000);
    assert!(!reserved(&rig));
    assert_eq!(rig.job("borrower").phase, Phase::Ended);
    assert_eq!(rig.job("borrower").outcome, outcome);
    assert_eq!(rig.job("borrower").ended_ms, Some(631_000));
    assert!(rig.job("borrower").fault.is_none());
    rig.step(636_000);
    assert_eq!(rig.job("replacement-borrower").phase, Phase::Running);
    assert_eq!(rig.job("replacement-borrower").host.as_deref(), Some("0"));
}

fn reject_unproven_host_loss_replies(rig: &mut Rig) {
    let proof = |host: &str, id: &str, cleaned, settled| {
        let mut attempt = crate::pool_service_tests::ended_attempt();
        attempt.host = "0".into();
        attempt.id = id.into();
        attempt.cleaned = cleaned;
        RunnerReply {
            host: Some(host.into()),
            attempt: Some(attempt),
            lent_create_settled: settled,
            ..Default::default()
        }
    };
    for reply in [
        RunnerReply {
            host: Some("0".into()),
            ..Default::default()
        },
        proof("1", "borrower", true, true),
        proof("0", "other", true, true),
        proof("0", "borrower", false, true),
        proof("0", "borrower", true, false),
    ] {
        crate::pool_service::settle_task(&mut rig.coordinator, "borrower", Ok(reply), 632_001)
            .unwrap();
        assert!(rig.job("borrower").host_lost_cpu_hold);
    }
}

#[test]
fn foreign_tools_pre_launch_refusal_after_host_loss_releases_only_the_hold() {
    let mut rig = Rig::lending(None);
    rig.submit(container("foreign-tools"));
    crate::pool_service::settle_task(&mut rig.coordinator, "@0", reply_of("0"), 1).unwrap();
    let id = "foreign-tools";
    let admitted = rig
        .coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_selected_on(|_, host| host == "0", |_, _| true)
        .unwrap();
    assert!(admitted
        .admission
        .tests_pool
        .is_some_and(|share| !share.lent));
    let job = rig.coordinator.state.jobs.get_mut(id).unwrap();
    job.host = Some(admitted.host);
    job.phase = Phase::Running;
    job.job_file
        .push_str("\nimage='minimal'\ntools=true\n[images.minimal]\ndockerfile='Dockerfile'\n");
    assert!(job.checks_launch_settlement());

    rig.coordinator.contact_tick(631_000).unwrap();
    assert!(rig.job(id).host_lost_cpu_hold);
    assert!(!rig.pool().hosts["0"].ledger.running().is_empty());
    assert_eq!(rig.job(id).contact, JobContact::HostLost);
    let outcome = rig.job(id).outcome.clone();
    let ended = rig.job(id).ended_ms;
    for (host, start_refused) in [("0", false), ("1", true), ("0", true)] {
        let verb = if start_refused {
            "runner-start"
        } else {
            "runner-poll"
        };
        let reply = RunnerReply {
            host: Some(host.into()),
            error: Some("no attempt".into()),
            safe_to_release: true,
            lent_create_settled: start_refused,
            ..Default::default()
        };
        let result = crate::runner_transport::runner_result(verb, reply);
        crate::pool_service::settle_task(&mut rig.coordinator, id, result, 631_001).unwrap();
        let held = host != "0" || !start_refused;
        assert_eq!(rig.job(id).host_lost_cpu_hold, held);
        assert_eq!(rig.pool().hosts["0"].ledger.running().is_empty(), !held);
        assert_eq!(rig.job(id).outcome, outcome);
        assert_eq!(rig.job(id).ended_ms, ended);
    }
}

#[test]
fn pool_host_loss_holds_a_model_cpu_until_cleaned() {
    let mut rig = Rig::new(&["linux/amd64"]);
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let ledger = &mut rig
        .coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger;
    ledger.reload(config);
    let submission = crate::coordinator_tests::tla_submission();
    let id = submission.id.clone();
    rig.submit(submission.clone());
    rig.step(1);
    assert_eq!(rig.job(&id).cpu_ids, [0]);
    // The runner has not confirmed the requested pause when contact is lost.
    assert!(rig.coordinator.state.freeze(&JobId::new(&id), true));
    rig.silence("0");
    rig.step(631_000);
    assert!(rig.job(&id).host_lost_cpu_hold);
    assert_eq!(rig.pool().hosts["0"].ledger.running()[0].cpus, [0]);
    assert!(rig
        .coordinator
        .submit(&submission, 631_001)
        .unwrap_err()
        .to_string()
        .contains("cleanup proof"));

    rig.answer("0");
    rig.ended.lock().unwrap().insert(id.clone());
    rig.step(632_000);
    assert!(!rig.job(&id).host_lost_cpu_hold);
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
    assert_eq!(rig.job(&id).contact, JobContact::HostLost);
}

fn interrupted_model_admission(instance: &str) -> (Rig, crate::Submission) {
    let mut rig = Rig::lending(None);
    let submission = crate::coordinator_tests::tla_submission();
    let id = submission.id.clone();
    rig.submit(submission.clone());
    // Retain can make contact first, but only info says whether starts can be fenced.
    crate::pool_service::settle_task(&mut rig.coordinator, "$0", reply_of("0"), 1).unwrap();
    crate::pool_service::tick(&mut rig.coordinator, &rig.remotes, &mut rig.tasks, 1).unwrap();
    assert_eq!(rig.job(&id).phase, Phase::Queued);
    let mut info = reply_of("0").unwrap();
    info.instance = Some(instance.into());
    info.model_dispatch_fence = true;
    crate::pool_service::settle_task(&mut rig.coordinator, "@0", Ok(info), 1).unwrap();
    // Fail after the admission is saved but before any start RPC is sent.
    fs::remove_file(rig.job(&id).tree.with_extension("tar.gz")).unwrap();
    crate::pool_service::tick(&mut rig.coordinator, &rig.remotes, &mut rig.tasks, 1).unwrap_err();
    assert!(!rig.tasks.contains_key(&id));
    let root = rig.root.path();
    rig.coordinator = Coordinator::open_pool(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        rig.pool().clone(),
        120_000,
    )
    .unwrap();
    rig.coordinator.start_contact_clocks(1);
    (rig, submission)
}

#[test]
fn predecessor_cannot_open_ledger_with_bound_model_admission() {
    let (rig, submission) = interrupted_model_admission("owner");
    assert_eq!(
        rig.job(&submission.id).model_dispatch_instance.as_deref(),
        Some("owner")
    );
    let path = rig.root.path().join("state.sqlite");
    let connection =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let schema: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    // Schema 7 is the latest mainline predecessor: its open rejects a newer user_version.
    assert!(
        schema > 7,
        "a schema-7 reader could open the bound admission ledger"
    );
}

#[test]
fn model_non_start_clears_hold_after_admission_save_and_restart() {
    let (mut rig, submission) = interrupted_model_admission("owner");
    let id = submission.id.clone();
    rig.coordinator.contact_tick(631_000).unwrap();
    assert!(rig.job(&id).host_lost_cpu_hold);
    assert_eq!(rig.job(&id).host.as_deref(), Some("0"));

    let proof = |host: &str, instance: &str, attempt: Option<&str>| RunnerReply {
        host: Some(host.into()),
        instance: Some(instance.into()),
        model_never_started: attempt.map(str::to_owned),
        safe_to_release: true,
        ..RunnerReply::default()
    };
    for reply in [
        proof("0", "owner", None),
        proof("1", "owner", Some(id.as_str())),
        proof("0", "replacement", Some(id.as_str())),
        proof("0", "owner", Some("previous-attempt")),
    ] {
        crate::pool_service::settle_task(&mut rig.coordinator, &id, Ok(reply), 631_001).unwrap();
        assert!(rig.job(&id).host_lost_cpu_hold);
    }
    // A running observation keeps the hold and explains why.
    let mut running = rig.remotes["0"]
        .call(&RunnerRequest::new("runner-poll", &id))
        .unwrap();
    running.instance = Some("owner".into());
    crate::pool_service::settle_task(&mut rig.coordinator, &id, Ok(running), 631_002).unwrap();
    assert!(rig.job(&id).host_lost_cpu_hold);
    assert!(rig
        .job(&id)
        .fault
        .as_deref()
        .unwrap()
        .contains("still running"));

    let recover =
        crate::pool_service::observing(&rig.coordinator, "runner-recover", rig.job(&id)).unwrap();
    assert_eq!(recover.model_dispatch_instance.as_deref(), Some("owner"));
    assert_eq!(recover.expected_host.as_deref(), Some("0"));
    let report = proof("0", "owner", Some(&recover.id));
    crate::pool_service::settle_task(&mut rig.coordinator, &id, Ok(report), 631_003).unwrap();
    assert!(!rig.job(&id).host_lost_cpu_hold);
    assert_eq!(rig.job(&id).ended_ms, Some(631_000));
    rig.coordinator.submit(&submission, 631_004).unwrap();
    rig.step(631_005);
    assert_eq!(rig.job(&id).phase, Phase::Running);
}

#[test]
fn active_model_recovery_cannot_release_on_absence_before_start_arrives() {
    let (mut rig, submission) = interrupted_model_admission("owner");
    let id = submission.id;
    for instance in ["owner", "replacement"] {
        let error = crate::runner_transport::RunnerFault {
            host: Some("0".into()),
            instance: Some(instance.into()),
            safe_to_release: true,
            start_refused: false,
            message: "ordinary absence".into(),
            engine_stalled_secs: None,
        };
        crate::pool_service::settle_task(&mut rig.coordinator, &id, Err(error.into()), 2).unwrap();
        assert_eq!(rig.job(&id).phase, Phase::Running);
    }
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id.clone_from(&id);
    attempt.host = "0".into();
    attempt.cleaned = true;
    let replacement = RunnerReply {
        host: Some("0".into()),
        instance: Some("replacement".into()),
        attempt: Some(attempt),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut rig.coordinator, &id, Ok(replacement), 2).unwrap();
    assert_eq!(rig.job(&id).phase, Phase::Running);

    let owner = Scripted(Box::new(|request| {
        assert_eq!(request.verb, "runner-recover");
        assert_eq!(request.model_dispatch_instance.as_deref(), Some("owner"));
        Ok(RunnerReply {
            host: Some("0".into()),
            instance: Some("owner".into()),
            model_never_started: Some(request.id.clone()),
            ..Default::default()
        })
    }));
    rig.remotes.insert("0".into(), Arc::new(owner));
    rig.tasks = crate::pool_service::recover_admissions(&rig.coordinator, &rig.remotes).unwrap();
    rig.settle(3);
    assert_eq!(rig.job(&id).phase, Phase::Ended);
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
}

#[test]
fn pool_start_preparation_timeout_settles_only_on_the_bound_model_runner() {
    let (mut rig, submission) = interrupted_model_admission("owner");
    let id = submission.id;
    let message = "docker volume create wrq-job: still running after 600s";
    for instance in ["replacement", "owner"] {
        let reply = RunnerReply {
            host: Some("0".into()),
            instance: Some(instance.into()),
            error: Some(message.into()),
            safe_to_release: true,
            lent_create_settled: true,
            ..RunnerReply::default()
        };
        let result = crate::runner_transport::runner_result("runner-recover", reply);
        crate::pool_service::settle_task(&mut rig.coordinator, &id, result, 2).unwrap();
        if instance == "replacement" {
            assert_eq!(rig.job(&id).phase, Phase::Running);
        }
    }
    assert_eq!(
        rig.job(&id).outcome,
        Some(wrq_runner::Outcome::Error(message.into()))
    );
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
}

#[test]
fn bound_model_releases_reservation_after_prelaunch_rejection() {
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let open = || {
        wrq_runner::Runner::open(
            root.path().join("attempts"),
            wrq_runner::RunnerConfig {
                host: "0".into(),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let runner = open();
    let (mut rig, submission) = interrupted_model_admission(runner.instance());
    let id = submission.id;
    let recover =
        crate::pool_service::observing(&rig.coordinator, "runner-recover", rig.job(&id)).unwrap();
    let mut start = recover.clone();
    start.verb = crate::runner_transport::MODEL_START.into();
    start.job = Some(rig.job(&id).clone());
    let reply = crate::runner_service_tests::respond_to(root.path(), &runner, &start);
    assert!(reply.error.as_deref().unwrap().contains("requires archive"));
    let result = crate::runner_transport::runner_result(&start.verb, reply);
    crate::pool_service::settle_task(&mut rig.coordinator, &id, result, 2).unwrap();
    assert_eq!(
        rig.job(&id).phase,
        Phase::Running,
        "no release on generic absence"
    );
    drop(runner);
    let runner = open();
    let reply = crate::runner_service_tests::respond_to(root.path(), &runner, &recover);
    let result = crate::runner_transport::runner_result(&recover.verb, reply);
    crate::pool_service::settle_task(&mut rig.coordinator, &id, result, 3).unwrap();
    assert_eq!(rig.job(&id).phase, Phase::Ended);
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
    let late = crate::runner_service_tests::respond_to(root.path(), &runner, &start);
    assert!(late.error.unwrap().contains("fenced against start"));
}

#[test]
fn replacement_contact_invalidates_model_capability_until_fresh_info() {
    let mut rig = Rig::lending(None);
    let submission = crate::coordinator_tests::tla_submission();
    let id = submission.id.clone();
    rig.submit(submission);
    let reply = |instance: &str, model_dispatch_fence| RunnerReply {
        host: Some("0".into()),
        instance: Some(instance.into()),
        model_dispatch_fence,
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut rig.coordinator, "@0", Ok(reply("old", true)), 1)
        .unwrap();
    rig.coordinator.contact_tick(151_000).unwrap();
    crate::pool_service::settle_task(
        &mut rig.coordinator,
        "$0",
        Ok(reply("replacement", false)),
        151_001,
    )
    .unwrap();
    // The old info can finish after the replacement's retain, even on the same tick.
    crate::pool_service::settle_task(&mut rig.coordinator, "@0", Ok(reply("old", false)), 151_001)
        .unwrap();
    crate::pool_service::tick(&mut rig.coordinator, &rig.remotes, &mut rig.tasks, 151_001).unwrap();
    assert_eq!(rig.job(&id).phase, Phase::Queued);
    crate::pool_service::settle_task(
        &mut rig.coordinator,
        "@0",
        Ok(reply("replacement", true)),
        151_002,
    )
    .unwrap();
    crate::pool_service::tick(&mut rig.coordinator, &rig.remotes, &mut rig.tasks, 151_002).unwrap();
    assert_eq!(
        rig.job(&id).model_dispatch_instance.as_deref(),
        Some("replacement")
    );
    rig.settle(151_003);
}

#[test]
fn replacement_refusal_releases_only_the_live_model_dispatch() {
    replacement_refusal(false, None);
}

#[test]
fn legacy_replacement_refusal_releases_hold_without_changing_host_lost_outcome() {
    replacement_refusal(true, Some("legacy"));
}

#[test]
fn same_instance_legacy_refusal_releases_live_model_dispatch() {
    replacement_refusal(false, Some("old"));
}

fn replacement_refusal(expire: bool, legacy_instance: Option<&str>) {
    let legacy_instance = legacy_instance.map(str::to_owned);
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::open(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig {
            host: "0".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut rig = Rig::lending(None);
    let submission = crate::coordinator_tests::tla_submission();
    let id = submission.id.clone();
    rig.submit(submission);
    let info = RunnerReply {
        host: Some("0".into()),
        instance: Some("old".into()),
        model_dispatch_fence: true,
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut rig.coordinator, "@0", Ok(info), 1).unwrap();
    let replacement = Scripted(Box::new(move |request| {
        assert_eq!(request.verb, crate::runner_transport::MODEL_START);
        let reply = if let Some(instance) = &legacy_instance {
            RunnerReply {
                host: Some("0".into()),
                instance: Some(instance.clone()),
                error: Some("unknown runner verb runner-model-start".into()),
                ..Default::default()
            }
        } else {
            crate::runner_service_tests::respond_to(root.path(), &runner, request)
        };
        crate::runner_transport::runner_result(&request.verb, reply)
    }));
    rig.remotes.insert("0".into(), Arc::new(replacement));
    crate::pool_service::tick(&mut rig.coordinator, &rig.remotes, &mut rig.tasks, 2).unwrap();
    assert!(rig.tasks.contains_key(&id));
    if expire {
        rig.coordinator.contact_tick(631_001).unwrap();
        assert!(rig.job(&id).host_lost_cpu_hold);
        rig.settle(631_002);
        assert_eq!(rig.job(&id).contact, JobContact::HostLost);
        assert_eq!(rig.job(&id).ended_ms, Some(631_001));
    } else {
        rig.settle(3);
    }
    assert_eq!(rig.job(&id).phase, Phase::Ended);
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
}

#[test]
fn pool_host_loss_blocks_exclusive_tla_reuse_on_reconnect() {
    let mut rig = Rig::new(&["linux/amd64"]);
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[container]\nmay_borrow_tla=true\nborrow_tla_max_cpus=1").unwrap();
    rig.coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger
        .reload(config);
    rig.submit(container("fill"));
    rig.step(1);
    rig.submit(container("borrower"));
    rig.step(2);
    assert_eq!(rig.job("borrower").cpu_ids, [0]);
    rig.silence("0");
    rig.step(631_000);
    rig.answer("0");
    rig.ended.lock().unwrap().insert("fill".into());
    rig.step(631_500);
    rig.submit(container("replacement-fill"));
    rig.step(632_000);
    let replacement = rig.job("replacement-fill");
    assert_eq!(replacement.phase, Phase::Running);
    assert_eq!(replacement.admitted.as_ref().unwrap().pool_size, Some(1));
    rig.submit(container("replacement-borrower"));
    rig.step(633_000);
    assert_eq!(rig.job("replacement-borrower").phase, Phase::Queued);
    prove_fenced_non_start(&mut rig);
    rig.step(637_000);
    assert_eq!(rig.job("replacement-borrower").cpu_ids, [0]);
}

fn prove_fenced_non_start(rig: &mut Rig) {
    // Inject a journaled binding and the replies to its release, independently of the fake's
    // observation stream. The runner-side test exercises how the epoch produces this proof.
    let root = rig.root.path();
    crate::image_fence::record(
        &root.join("pool-image-intake.json"),
        &serde_json::json!({
            "borrower": {"epochs": {"0": "epoch"}}
        }),
    )
    .unwrap();
    let fence = &mut rig.coordinator.pool_fence;
    *fence = crate::pool_image_fence::PoolFence::load(root).unwrap();
    let key = crate::pool_image_fence::RELEASE_TASK;
    for (index, (host, not_accepted)) in [("1", true), ("0", false), ("0", true)]
        .into_iter()
        .enumerate()
    {
        let now = 634_000 + 1_000 * index as u64;
        rig.coordinator.pool_fence.release(
            &rig.coordinator.state.jobs,
            &rig.remotes,
            &mut rig.tasks,
            now,
        );
        let _ = rig.tasks.remove(key).unwrap().join().unwrap();
        let reply = RunnerReply {
            host: Some(host.into()),
            not_accepted,
            ..Default::default()
        };
        crate::pool_service::settle_task(&mut rig.coordinator, key, Ok(reply), now).unwrap();
        assert_eq!(rig.job("borrower").host_lost_cpu_hold, index < 2);
        assert_eq!(
            rig.coordinator.pool_fence.token("borrower", "0").is_some(),
            index < 2
        );
    }
}

#[test]
fn first_startup_list_reports_renewed_lost_contact_grace() {
    let platforms = ["linux/amd64"];
    let mut rig = Rig::new(&platforms);
    rig.submit(container("restart-contact"));
    rig.step(0);
    rig.coordinator.contact_tick(150_000).unwrap();
    assert_eq!(rig.job("restart-contact").grace_left_secs, Some(480));
    rig.silence("0");
    let Rig {
        coordinator,
        remotes,
        root,
        ..
    } = rig;
    drop(coordinator);
    let http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "0").unwrap();
    let list = http.client_list_context();
    let before = crate::service::now();
    // Skip the service loop so only the initial snapshot can be read.
    crate::pool_service::serve_inner(
        root.path(),
        crate::pool_config_tests::pool(&platforms),
        120_000,
        crate::ArchiveLimits::default(),
        &AtomicBool::new(true),
        Some(http),
        &remotes,
        None,
    )
    .unwrap();
    let listing = list
        .client_ls(&crate::Request::new("ls"), None, None)
        .unwrap();
    let [job] = listing.jobs.as_slice() else {
        panic!("expected one job");
    };
    assert_eq!(job.id, "restart-contact");
    assert_eq!(job.grace_left_secs, Some(600));
    let wrq_api::types::ClientContact::ClientContactLost(contact) = &job.contact else {
        panic!("expected lost contact, got {:?}", job.contact);
    };
    assert!((before..=crate::service::now()).contains(&contact.lost_contact.since_ms));
}

#[test]
fn restart_renews_lost_contact_grace_with_an_early_tick() {
    restart_during_lost_contact(629_999, false);
}

#[test]
fn restart_renews_lost_contact_grace_with_a_tick_at_silence() {
    restart_during_lost_contact(630_000, false);
}

#[test]
fn restarted_grace_can_expire_on_the_first_tick() {
    restart_during_lost_contact(1_200_000, false);
}

#[test]
fn an_answer_clears_lost_contact_during_restart_grace() {
    restart_during_lost_contact(629_999, true);
}

fn restart_during_lost_contact(first_tick: u64, answers: bool) {
    const DEADLINE: u64 = 1_200_000;
    let mut rig = Rig::new(&["linux/amd64"]);
    let id = "restart-contact";
    rig.submit(container(id));
    rig.step(0);
    rig.coordinator.contact_tick(150_000).unwrap();
    let lost = JobContact::LostContact { since_ms: 30_000 };
    assert_eq!(rig.job(id).contact, lost);

    let root = rig.root.path();
    let mut reopened = Coordinator::open_pool(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    reopened.start_contact_clocks(600_000);
    let renewed = JobContact::LostContact { since_ms: 600_000 };
    assert_eq!(reopened.state.jobs[id].phase, Phase::Running);
    assert_eq!(reopened.state.jobs[id].contact, renewed);
    assert_eq!(reopened.state.jobs[id].grace_left_secs, Some(600));

    if first_tick < DEADLINE {
        reopened.contact_tick(first_tick).unwrap();
        assert!(!reopened.state.pool.as_ref().unwrap().hosts["0"].available);
        assert_eq!(reopened.state.jobs[id].phase, Phase::Running);
        assert_eq!(reopened.state.jobs[id].contact, renewed);
        assert_eq!(
            reopened.state.jobs[id].grace_left_secs,
            Some((DEADLINE - first_tick) / 1000)
        );
        if answers {
            reopened.host_answered("0", first_tick);
            assert!(reopened.state.pool.as_ref().unwrap().hosts["0"].available);
            assert_eq!(reopened.state.jobs[id].contact, JobContact::Running);
            assert_eq!(reopened.state.jobs[id].grace_left_secs, None);
            return;
        }
        reopened.contact_tick(DEADLINE - 1).unwrap();
        assert_eq!(reopened.state.jobs[id].contact, renewed);
    }
    reopened.contact_tick(DEADLINE).unwrap();
    assert!(reopened.ended_host_lost(id));
    reopened.host_answered("0", DEADLINE + 1);
    assert_eq!(reopened.state.jobs[id].phase, Phase::Ended);
    assert_eq!(reopened.state.jobs[id].ended_ms, Some(DEADLINE));
}

#[test]
fn a_returning_host_settles_a_job_that_kept_running() {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("job-1"));
    rig.step(0);
    rig.silence("0");
    rig.step(31_000);
    rig.step(151_000);
    assert_eq!(
        rig.pool().host_state("0").map(HostState::name),
        Some("down")
    );
    assert!(matches!(
        rig.job("job-1").contact,
        JobContact::LostContact { .. }
    ));
    rig.answer("0");
    rig.step(200_000);
    let job = rig.job("job-1");
    assert_eq!(job.contact, JobContact::Running);
    assert_eq!(job.grace_left_secs, None);
    assert_eq!(
        job.phase,
        Phase::Running,
        "a job that kept running is not killed"
    );
    assert_eq!(job.outcome, None);
    assert!(rig.pool().hosts["0"].available);
    assert!(!rig.called("0 runner-cancel"));
    // Its containers and files then show how it really ended.
    rig.ended.lock().unwrap().insert("job-1".into());
    rig.step(201_000);
    rig.step(202_000);
    assert_eq!(rig.job("job-1").phase, Phase::Ended);
    assert_eq!(rig.job("job-1").outcome, Some(Outcome::Passed));
}

#[test]
fn a_pinned_tla_run_waits_for_its_host() {
    a_pinned_run_waits_for_its_host(crate::coordinator_tests::tla_submission());
}

#[test]
fn a_pinned_quint_run_waits_for_its_host() {
    a_pinned_run_waits_for_its_host(crate::coordinator_tests::quint_submission());
}

fn a_pinned_run_waits_for_its_host(tla: crate::Submission) {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    let id = tla.id.clone();
    rig.submit(tla.clone());
    rig.step(0);
    assert_eq!(rig.job(&id).host.as_deref(), Some("0"));
    // The run failed with a fault; submitting it again pins the new attempt to host 0.
    let job = rig.coordinator.state.jobs.get_mut(&id).unwrap();
    job.phase = Phase::Ended;
    job.outcome = Some(Outcome::Error("runner fault".into()));
    rig.coordinator.state.finish(&JobId::new(&id));
    rig.submit(tla);
    assert_eq!(rig.job(&id).host.as_deref(), Some("0"));
    assert_eq!(rig.job(&id).phase, Phase::Queued);
    rig.silence("0");
    rig.step(31_000);
    rig.step(151_000);
    assert_eq!(
        rig.pool().host_state("0").map(HostState::name),
        Some("down")
    );
    rig.step(152_000);
    assert_eq!(
        rig.job(&id).phase,
        Phase::Queued,
        "host 1 is free, but the run is pinned"
    );
    let Some(wrq_core::Outlook::Waits(reason)) = rig.pool().outlook(&JobId::new(&id)) else {
        panic!("expected the pinned run to wait");
    };
    assert!(reason.contains("pinned to 0"), "{reason}");
    rig.answer("0");
    rig.step(200_000);
    rig.step(201_000);
    assert_eq!(rig.job(&id).host.as_deref(), Some("0"));
    assert_eq!(rig.job(&id).phase, Phase::Running);
}

/// A runner whose replies are scripted by the test.
struct Scripted(Box<dyn Fn(&RunnerRequest) -> Result<RunnerReply> + Send + Sync>);

impl RunnerClient for Scripted {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        (self.0)(request)
    }
}

fn reply_of(host: &str) -> Result<RunnerReply> {
    Ok(RunnerReply {
        host: Some(host.into()),
        version: wrq_core::PROTOCOL_VERSION,
        ..RunnerReply::default()
    })
}

fn fault_of(host: Option<&str>) -> anyhow::Error {
    crate::runner_transport::RunnerFault {
        message: "no such attempt".into(),
        safe_to_release: false,
        start_refused: false,
        host: host.map(Into::into),
        instance: None,
        engine_stalled_secs: None,
    }
    .into()
}

#[test]
fn only_the_hosts_own_runner_has_answered() {
    use crate::pool_contact::answer_of;
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    rig.submit(container("job-1"));
    rig.step(0);
    let c = &rig.coordinator;
    // Every kind of task must hear its own host's runner.
    for (id, host) in [("@1", "1"), ("$1", "1"), ("job-1", "0"), ("~job-1", "0")] {
        assert_eq!(
            answer_of(c, id, &reply_of(host)),
            Some((host.into(), true)),
            "{id}"
        );
        let other = if host == "0" { "1" } else { "0" };
        assert_eq!(
            answer_of(c, id, &reply_of(other)),
            Some((host.into(), false)),
            "{id}"
        );
    }
    // An older runner names no host in an attempt reply; the attempt's host stands in for it.
    let attempt = RunnerReply {
        attempt: Some(crate::pool_service_tests::ended_attempt()),
        ..RunnerReply::default()
    };
    assert_eq!(
        answer_of(c, "job-1", &Ok(attempt)),
        Some(("0".into(), true))
    );
    assert_eq!(
        answer_of(c, "job-1", &Ok(RunnerReply::default())),
        Some(("0".into(), false))
    );
    // A runner's own error is an answer if it names the host; a dead or slow transport is a miss.
    assert_eq!(
        answer_of(c, "job-1", &Err(fault_of(Some("0")))),
        Some(("0".into(), true))
    );
    assert_eq!(
        answer_of(c, "job-1", &Err(fault_of(Some("1")))),
        Some(("0".into(), false))
    );
    assert_eq!(
        answer_of(c, "job-1", &Err(fault_of(None))),
        Some(("0".into(), false))
    );
    let timeout = Err(anyhow::anyhow!("runner transport: timed out"));
    assert_eq!(answer_of(c, "job-1", &timeout), Some(("0".into(), false)));
    // A task of no placed job names no host.
    assert_eq!(answer_of(c, "gone", &reply_of("0")), None);
    assert_eq!(answer_of(c, "~gone", &reply_of("0")), None);
}

#[test]
fn a_retention_reply_from_another_runner_does_not_enable_placement() {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    rig.coordinator.start_contact_clocks(0);
    assert!(!rig.pool().hosts["0"].available);
    // Host 0's context reaches host 1's runner: neither call counts.
    for id in ["@0", "$0"] {
        crate::pool_service::settle_task(&mut rig.coordinator, id, reply_of("1"), 1_000).unwrap();
    }
    assert!(!rig.pool().hosts["0"].available);
    crate::pool_service::settle_task(&mut rig.coordinator, "$0", reply_of("0"), 2_000).unwrap();
    assert!(rig.pool().hosts["0"].available);
}

#[test]
fn a_final_observation_of_a_returning_host_leaves_no_lost_contact() {
    let (mut rig, _, _) = grace_race();
    reply_after_silence(&mut rig, 200_000, true);
    rig.coordinator.contact_tick(200_000).unwrap();
    assert_eq!(rig.job("job-1").contact, JobContact::Running);
    assert_eq!(rig.job("job-1").outcome, Some(Outcome::Passed));
}

#[test]
fn expiry_precedence_preserves_a_terminal_reply_processed_first() {
    for delay in [0, 1] {
        let (mut rig, _, deadline) = grace_race();
        let at = deadline + delay;
        reply_after_silence(&mut rig, at, true);
        rig.coordinator.contact_tick(at).unwrap();
        assert_eq!(rig.job("job-1").contact, JobContact::Running);
        assert_eq!(rig.job("job-1").outcome, Some(Outcome::Passed));
    }
}

#[test]
fn expiry_precedence_preserves_host_lost_when_the_tick_is_processed_first() {
    let (mut rig, _, deadline) = grace_race();
    rig.coordinator.contact_tick(deadline).unwrap();
    let lost = rig.job("job-1").outcome.clone();
    assert!(matches!(&lost, Some(Outcome::Error(message)) if message.starts_with("host lost:")));
    reply_after_silence(&mut rig, deadline, true);
    assert!(rig.pool().host_state("0").unwrap().is_up());
    assert!(!rig.job("job-1").host_lost_cpu_hold);
    assert!(rig.pool().hosts["0"].available);
    assert_eq!(rig.job("job-1").contact, JobContact::HostLost);
    assert_eq!(rig.job("job-1").outcome, lost);
    assert_eq!(rig.job("job-1").ended_ms, Some(deadline));
}

#[test]
fn expiry_precedence_tick_first_keeps_host_unavailable_for_an_uncleaned_reply() {
    let (mut rig, _, deadline) = grace_race();
    rig.coordinator.contact_tick(deadline).unwrap();
    rig.answer("0");
    rig.ended.lock().unwrap().insert("job-1".into());
    let mut reply = rig.remotes["0"]
        .call(&RunnerRequest::new("runner-poll", "job-1"))
        .unwrap();
    reply.attempt.as_mut().unwrap().cleaned = false;

    crate::pool_service::settle_task(&mut rig.coordinator, "job-1", Ok(reply), deadline).unwrap();

    assert!(rig.pool().host_state("0").unwrap().is_up());
    assert!(!rig.pool().hosts["0"].available);
    assert!(rig.job("job-1").host_lost_cpu_hold);
}

#[test]
fn expiry_precedence_tick_first_keeps_a_live_attempts_capacity() {
    let (mut rig, _, deadline) = grace_race();
    rig.coordinator.contact_tick(deadline).unwrap();
    reply_after_silence(&mut rig, deadline, false);
    rig.submit(container("replacement"));
    rig.step(deadline);
    assert_eq!(rig.job("replacement").phase, Phase::Queued);
    assert_eq!(rig.pool().hosts["0"].ledger.held_memory_mib(), 128);
    assert_eq!(rig.job("job-1").contact, JobContact::HostLost);
    assert_eq!(rig.job("job-1").ended_ms, Some(deadline));

    reply_after_silence(&mut rig, deadline + 1, true);
    rig.step(deadline + 1);
    assert_eq!(rig.job("replacement").phase, Phase::Running);
    assert_eq!(rig.job("job-1").contact, JobContact::HostLost);
    assert_eq!(rig.job("job-1").ended_ms, Some(deadline));
}

#[test]
fn expiry_precedence_keeps_a_live_reservation_after_a_late_reply() {
    let (mut rig, policy, deadline) = grace_race();
    let late = deadline + 1;
    reply_after_silence(&mut rig, late, false);
    rig.submit(container("replacement"));
    rig.step(late);
    assert_eq!(rig.job("job-1").contact, JobContact::Running);
    assert_eq!(rig.job("job-1").grace_left_secs, None);
    assert_eq!(rig.job("job-1").phase, Phase::Running);
    assert_eq!(rig.job("replacement").phase, Phase::Queued);

    // The returning answer reset the silence clock; a new outage gets its own grace.
    rig.coordinator
        .contact_tick(late + policy.silent_after_secs * 1000)
        .unwrap();
    assert_eq!(
        rig.job("job-1").grace_left_secs,
        Some(policy.lost_grace_secs)
    );
}

fn grace_race() -> (Rig, wrq_core::ContactPolicy, u64) {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("job-1"));
    rig.step(0);
    let policy = rig.pool().hosts["0"].ledger.config().contact;
    let since = policy.silent_after_secs * 1000;
    rig.silence("0");
    rig.coordinator
        .contact_tick(since + policy.down_after_secs * 1000)
        .unwrap();
    assert_eq!(
        rig.job("job-1").contact,
        JobContact::LostContact { since_ms: since }
    );
    (rig, policy, since + policy.lost_grace_secs * 1000)
}

fn reply_after_silence(rig: &mut Rig, at: u64, ended: bool) {
    rig.answer("0");
    if ended {
        rig.ended.lock().unwrap().insert("job-1".into());
    }
    let poll = rig.remotes["0"].call(&RunnerRequest::new("runner-poll", "job-1"));
    crate::pool_service::settle_task(&mut rig.coordinator, "job-1", poll, at).unwrap();
}

#[test]
fn a_log_page_counts_as_contact_only_from_the_jobs_own_runner() {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("job-1"));
    rig.step(0);
    let job = rig.job("job-1").clone();
    let fetch = |client: Scripted| {
        let remotes = Runners::from([("0".into(), Arc::new(client) as Arc<dyn RunnerClient>)]);
        let replied = std::cell::RefCell::new(Vec::new());
        let page = crate::pool_service::fetch_logs(&remotes, &job, 0, &replied);
        (page.is_ok(), replied.take())
    };
    assert_eq!(
        fetch(Scripted(Box::new(|_| reply_of("0")))),
        (true, vec!["0".to_owned()])
    );
    assert_eq!(
        fetch(Scripted(Box::new(|_| reply_of("1")))),
        (false, vec![])
    );
    assert_eq!(
        fetch(Scripted(Box::new(|_| Err(fault_of(Some("0")))))),
        (false, vec!["0".to_owned()])
    );
    assert_eq!(
        fetch(Scripted(Box::new(|_| Err(fault_of(Some("1")))))),
        (false, vec![])
    );
    assert_eq!(
        fetch(Scripted(Box::new(|_| bail!("runner transport: timed out")))),
        (false, vec![])
    );
}

/// A paused TLA run with a kept checkpoint on host 0, whose runner then goes silent.
fn paused_run_on_a_silent_host() -> (Rig, String, crate::Request) {
    let mut rig = Rig::new(&["linux/amd64"]);
    let mut tla = crate::coordinator_tests::tla_submission();
    tla.source.project = "model-project".into();
    tla.source.branch = Some("model-branch".into());
    tla.source.repository = Some("git.example/model/repo".into());
    let id = tla.id.clone();
    rig.submit(tla);
    rig.step(0);
    rig.coordinator.state.finish(&JobId::new(&id));
    let job = rig.coordinator.state.jobs.get_mut(&id).unwrap();
    job.phase = Phase::Paused;
    job.outcome = Some(Outcome::Paused("at cap".into()));
    job.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: id.clone(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    rig.coordinator.runners = rig.remotes.clone();
    rig.silence("0");
    rig.step(31_000);
    assert_eq!(
        rig.pool().host_state("0").map(HostState::name),
        Some("silent")
    );
    let mut resume = crate::Request::new("resume");
    resume.id = Some(id.clone());
    (rig, id, resume)
}

#[test]
fn pool_job_source_is_retained_on_submit_and_resume() {
    let mut rig = Rig::new(&["linux/amd64"]);
    let mut tla = crate::coordinator_tests::tla_submission();
    tla.source.project = "model-project".into();
    tla.source.branch = Some("model-branch".into());
    tla.source.repository = Some("git.example/model/repo".into());
    rig.submit(tla);
    let queued = serde_json::to_value(rig.pool()).unwrap();
    let source = &queued["waiting"][0]["source"];
    assert_eq!(source["project"], "model-project");
    assert_eq!(source["branch"], "model-branch");
    assert_eq!(source["repository"], "git.example/model/repo");
    assert!(source["forge"].is_null());

    let (mut rig, id, resume) = paused_run_on_a_silent_host();
    rig.answer("0");
    rig.coordinator.handle(&resume, 33_000).unwrap();
    let saved = serde_json::to_value(rig.pool()).unwrap();
    assert_eq!(saved["waiting"][0]["request"]["id"], id);
    assert_eq!(&saved["waiting"][0]["source"], source);
}

#[test]
fn a_checkpoint_check_counts_as_contact_when_the_hosts_runner_replies() {
    let (mut rig, id, resume) = paused_run_on_a_silent_host();
    // A dead transport is a miss and the resume is refused.
    rig.coordinator.handle(&resume, 32_000).unwrap_err();
    assert_eq!(
        rig.pool().host_state("0").map(HostState::name),
        Some("silent")
    );
    // Another runner's reply is no contact either.
    let wrong = Scripted(Box::new(|_| reply_of("1")));
    rig.coordinator
        .runners
        .insert("0".into(), Arc::new(wrong) as Arc<dyn RunnerClient>);
    rig.coordinator.handle(&resume, 32_000).unwrap_err();
    assert_eq!(
        rig.pool().host_state("0").map(HostState::name),
        Some("silent")
    );
    // The host's own reply is contact, and the resume is queued.
    rig.coordinator.runners = rig.remotes.clone();
    rig.answer("0");
    rig.coordinator.handle(&resume, 33_000).unwrap();
    assert_eq!(rig.pool().host_state("0").map(HostState::name), Some("up"));
    assert_eq!(rig.job(&id).phase, Phase::Queued);
}

#[test]
fn a_refused_resume_still_counts_the_hosts_own_error_reply_as_contact() {
    let (mut rig, id, resume) = paused_run_on_a_silent_host();
    let missing = Scripted(Box::new(|_| Err(fault_of(Some("0")))));
    rig.coordinator
        .runners
        .insert("0".into(), Arc::new(missing) as Arc<dyn RunnerClient>);
    rig.coordinator.handle(&resume, 32_000).unwrap_err();
    // The refusal gave the queue back, but the host did answer.
    assert_eq!(rig.pool().host_state("0").map(HostState::name), Some("up"));
    assert_eq!(rig.job(&id).phase, Phase::Paused);
    assert!(rig.pool().hosts["0"].available);
}

#[test]
fn a_single_host_coordinator_and_a_job_on_an_unknown_host_ignore_contact() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = crate::store_tests::state().ledger.config().clone();
    let mut single = Coordinator::open(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        config,
        120_000,
    )
    .unwrap();
    single.start_contact_clocks(0);
    single.host_answered("0", 1);
    single.contact_tick(2).unwrap();
    assert!(single.state.pool.is_none());

    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("job-1"));
    rig.step(0);
    let job = rig.coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("ghost".into());
    rig.coordinator.contact_tick(1_000_000).unwrap();
    assert_eq!(rig.job("job-1").phase, Phase::Running);
    assert_eq!(rig.job("job-1").contact, JobContact::Running);
    rig.coordinator.state.jobs.get_mut("job-1").unwrap().host = None;
    rig.coordinator.contact_tick(1_000_001).unwrap();
    assert_eq!(rig.job("job-1").phase, Phase::Running);
}

#[test]
fn stalled_engine_replies_do_not_count_as_host_answers() {
    let responsive_reply = RunnerReply {
        host: Some("pve1".into()),
        ..RunnerReply::default()
    };
    let stalled_reply = RunnerReply {
        host: Some("pve1".into()),
        engine_stalled_secs: Some(30),
        ..RunnerReply::default()
    };
    assert!(crate::pool_contact::replied("pve1", &Ok(responsive_reply)));
    assert!(!crate::pool_contact::replied("pve1", &Ok(stalled_reply)));

    let responsive_fault: anyhow::Error = crate::runner_transport::RunnerFault {
        message: "busy".into(),
        safe_to_release: false,
        start_refused: false,
        host: Some("pve1".into()),
        instance: None,
        engine_stalled_secs: None,
    }
    .into();
    let stalled_fault: anyhow::Error = crate::runner_transport::RunnerFault {
        message: "container engine polling stalled for 30 s".into(),
        safe_to_release: false,
        start_refused: false,
        host: Some("pve1".into()),
        instance: None,
        engine_stalled_secs: Some(30),
    }
    .into();
    assert!(crate::pool_contact::replied("pve1", &Err(responsive_fault)));
    assert!(!crate::pool_contact::replied("pve1", &Err(stalled_fault)));

    // Exercise note_engine_stall on a runner whose container listing fails past engine_stall_after.
    let fake = wrq_runner::MockEngine::install();
    fake.on_call(|_, op| {
        op.starts_with("list_containers")
            .then(|| Err(std::io::Error::other("frozen")))
    });
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut cfg = wrq_runner::RunnerConfig::default();
    cfg.engine_stall_after = std::time::Duration::from_millis(1);
    let runner = wrq_runner::Runner::open(dir.path().to_owned(), cfg).unwrap();
    runner.sample_stats();
    wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(5));
    let mut info_reply = RunnerReply::default();
    crate::runner_service::note_engine_stall(&runner, true, &mut info_reply);
    assert!(info_reply.engine_stalled_secs.is_some());
    assert!(info_reply
        .error
        .as_deref()
        .is_some_and(|msg| msg.contains("container engine polling stalled")));
    let mut retain_reply = RunnerReply::default();
    crate::runner_service::note_engine_stall(&runner, false, &mut retain_reply);
    assert!(retain_reply.engine_stalled_secs.is_some());
    assert!(retain_reply.error.is_none());

    // Exercise fetch_logs / logs_checked: stalled runner returns logs without recording host answer.
    struct StalledLogRemote {
        stalled: Option<u64>,
    }
    impl crate::runner_transport::RunnerClient for StalledLogRemote {
        fn call(
            &self,
            _request: &crate::runner_transport::RunnerRequest,
        ) -> anyhow::Result<RunnerReply> {
            Ok(RunnerReply {
                host: Some("0".into()),
                engine_stalled_secs: self.stalled,
                logs: Vec::new(),
                cursor: 1,
                ..RunnerReply::default()
            })
        }
    }
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("log-job"));
    rig.step(0);
    let job = rig.job("log-job").clone();
    let mut remotes: crate::runner_transport::Runners = std::collections::BTreeMap::new();
    remotes.insert(
        "0".into(),
        std::sync::Arc::new(StalledLogRemote { stalled: Some(45) }),
    );
    let replied = std::cell::RefCell::new(Vec::new());
    let page = crate::pool_service::fetch_logs(&remotes, &job, 0, &replied).unwrap();
    assert_eq!(page.cursor, 1);
    assert!(replied.borrow().is_empty());
    remotes.insert(
        "0".into(),
        std::sync::Arc::new(StalledLogRemote { stalled: None }),
    );
    let page = crate::pool_service::fetch_logs(&remotes, &job, 0, &replied).unwrap();
    assert_eq!(page.cursor, 1);
    assert_eq!(replied.borrow().as_slice(), ["0"]);

    // Exercise settle_retired_placement: stalled runner releases placement without answering host.
    rig.coordinator.contact_tick(30_000).unwrap();
    assert_eq!(
        rig.pool().host_state("0"),
        Some(HostState::Silent { since_ms: 30_000 })
    );
    rig.coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .retired_placements
        .insert(
            "ret-1".into(),
            wrq_core::RetiredPlacement {
                host: "0".into(),
                instance: "inst-0".into(),
                deadline_ms: 999_999,
            },
        );
    let cleaned_stalled = RunnerReply {
        host: Some("0".into()),
        instance: Some("inst-0".into()),
        placement_cleaned: true,
        engine_stalled_secs: Some(45),
        ..RunnerReply::default()
    };
    crate::pool_service::settle_retired_placement(
        &mut rig.coordinator,
        "ret-1",
        Ok(cleaned_stalled),
        31_000,
    )
    .unwrap();
    assert!(!rig.pool().has_retired_placement("0"));
    assert_eq!(
        rig.pool().host_state("0"),
        Some(HostState::Silent { since_ms: 30_000 })
    );
}

#[test]
fn started_host_lost_job_releases_hold_when_runner_loses_attempt_record() {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("started-lost"));
    rig.step(1);
    assert_eq!(rig.job("started-lost").phase, Phase::Running);
    assert!(rig.job("started-lost").attempt.is_some());

    rig.silence("0");
    rig.step(631_000);
    assert_eq!(rig.job("started-lost").phase, Phase::Ended);
    assert!(rig.job("started-lost").host_lost_cpu_hold);
    assert!(!rig.pool().hosts["0"].ledger.running().is_empty());

    // A wrong-instance fault for a bound model job must NOT escalate cleaning_up.
    rig.coordinator
        .state
        .jobs
        .get_mut("started-lost")
        .unwrap()
        .model_dispatch_instance = Some("owner".into());
    let wrong_instance_fault = RunnerReply {
        host: Some("0".into()),
        instance: Some("replacement".into()),
        error: Some("read attempt state: No such file or directory".into()),
        safe_to_release: false,
        ..Default::default()
    };
    crate::pool_service::settle_task(
        &mut rig.coordinator,
        "started-lost",
        crate::runner_transport::runner_result("runner-recover", wrong_instance_fault),
        631_000,
    )
    .unwrap();
    assert!(!rig.job("started-lost").cleaning_up);
    rig.coordinator
        .state
        .jobs
        .get_mut("started-lost")
        .unwrap()
        .model_dispatch_instance = None;

    // First runner-recover fails with safe_to_release = false (surviving containers, missing record):
    // manager escalates to runner-cancel on the next tick.
    let unsafe_fault = RunnerReply {
        host: Some("0".into()),
        error: Some("read attempt state: No such file or directory".into()),
        safe_to_release: false,
        ..Default::default()
    };
    crate::pool_service::settle_task(
        &mut rig.coordinator,
        "started-lost",
        crate::runner_transport::runner_result("runner-recover", unsafe_fault),
        631_001,
    )
    .unwrap();
    assert!(rig.job("started-lost").host_lost_cpu_hold);
    assert!(rig.job("started-lost").cleaning_up);

    // Step dispatch_observations while cleaning_up == true and verify it dispatches runner-cancel.
    let cancel_dispatched = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_flag = Arc::clone(&cancel_dispatched);
    rig.remotes.insert(
        "0".into(),
        Arc::new(Scripted(Box::new(move |request| {
            if request.verb == "runner-cancel" {
                cancel_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                return crate::runner_transport::runner_result(
                    "runner-cancel",
                    RunnerReply {
                        host: Some("0".into()),
                        error: Some("read attempt state: No such file or directory".into()),
                        safe_to_release: true,
                        ..Default::default()
                    },
                );
            }
            Ok(RunnerReply {
                host: Some("0".into()),
                ..Default::default()
            })
        }))),
    );
    rig.step(631_002);
    assert!(cancel_dispatched.load(std::sync::atomic::Ordering::SeqCst));
    assert!(!rig.job("started-lost").host_lost_cpu_hold);
    assert!(!rig.job("started-lost").cleaning_up);
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
}
