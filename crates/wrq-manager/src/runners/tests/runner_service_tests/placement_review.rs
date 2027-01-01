// r[verify cluster.placement-successor-runner]
#[test]
fn placement_review_refuses_a_nonzero_attempt_before_create() {
    refused_placement_offer(1, sleeping_archive(), "first attempt");
}

// r[verify cluster.placement-preflight]
#[test]
fn placement_review_refuses_build_in_resolved_dependency_before_create() {
    let archive = compose_archive(b"services:\n  job:\n    image: alpine:3.20\n    depends_on: [side]\n  side:\n    image: alpine:3.20\n    build: .\n");
    refused_placement_offer(0, archive, "Compose builds");
}

// r[verify cluster.placement-preflight]
#[test]
fn placement_review_refuses_registry_pulls_inside_create() {
    let refresh =
        compose_archive(b"services:\n  job:\n    image: alpine:3.20\n    pull_policy: always\n");
    refused_placement_offer(0, refresh, "does not support image refresh");
    let mount = compose_archive(b"services:\n  job:\n    image: alpine:3.20\n    volumes: [{type: image, source: missing.invalid/mount:1, target: /mount}]\n");
    refused_placement_offer(0, mount, "does not support image-backed mounts");
    let model = compose_archive(b"models: {example: {model: other:1}}\nservices: {job: {image: alpine:3.20, models: [example]}}\n");
    refused_placement_offer(0, model, "does not support Compose models or providers");
}

fn refused_placement_offer(number: u64, archive: String, expected: &str) {
    use std::io::Write as _;
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (mut job, _) = submitted(&root);
    job.attempt_number = number;
    let runner = wrq_runner::Runner::open(root.join("attempts"), Default::default()).unwrap();
    let expiry = root.join("placement-expiry");
    fs::create_dir(&expiry).unwrap();
    let ready = fs::File::create(expiry.join("settlement-ready")).unwrap();
    let engine = fake.docker(&["info", "--format", "{{.DockerRootDir}}"]);
    assert_eq!(engine.code, 0);
    write!(&ready, "{}\n{}", runner.instance(), engine.text().trim()).unwrap();
    ready.try_lock().unwrap();
    let reply = placement_wire_call(
        &root,
        &runner,
        crate::runner_transport::PLACEMENT_PREPARE,
        serde_json::json!({
            "id": job.attempt_id(), "expected_host": runner.config().host, "job": job, "archive": archive,
            "admission": {"id": job.id, "cpus": [0], "borrowed": [], "memory_mib": 128},
            "placement_prepare_instance": runner.instance(),
            "placement_prepare_until": wire_time(crate::service::now() + 30_000)
        }),
    );
    if runner.attempt(&job.id).is_ok() {
        runner.cancel(&job.id).unwrap();
    }
    assert!(
        !fake
            .calls()
            .iter()
            .any(|call| call.contains(" create --build") || call.contains(" create --no-build")),
        "a refused placement reached Compose create: {reply}"
    );
    assert!(reply.to_string().contains(expected), "{reply}");
}
