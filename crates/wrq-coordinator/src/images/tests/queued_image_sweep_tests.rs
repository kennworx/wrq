use crate::{fixtures, Coordinator, SqliteStore, Submission};
use std::{path::Path, sync::Arc};
use wrq_runner::MockEngine;
use wrq_runner::{Runner, RunnerConfig};

fn service(root: &Path) -> Coordinator<SqliteStore> {
    let config = "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";
    let config = wrq_core::HostConfig::parse(config).unwrap();
    let store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let mut service = Coordinator::open(store, root.into(), config, 120_000).unwrap();
    let runner = Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap();
    service.local_runner = Some(Arc::new(runner));
    service
}

fn submission(id: &str, compose: &str, dockerfile: &str) -> Submission {
    let mut job = fixtures::container_submission(id).unwrap();
    job.archive = crate::archive_tests::archive_files(&[
        ("compose.yml", compose),
        ("Dockerfile", dockerfile),
    ]);
    job
}

fn image(fake: &MockEngine, root: &Path, tag: &str) -> String {
    fake.image(tag, root);
    inspected_id(fake, tag)
}

fn inspected_id(fake: &MockEngine, tag: &str) -> String {
    let inspected = fake.docker(&["image", "inspect", tag]);
    let images: serde_json::Value = serde_json::from_slice(&inspected.stdout).unwrap();
    images[0]["Id"].as_str().unwrap().to_owned()
}

#[expect(
    clippy::unwrap_in_result,
    reason = "fixture failures are not queue vetoes"
)]
fn reserve(
    service: &Coordinator<SqliteStore>,
    id: &str,
) -> Option<wrq_runner::QueuedImageReservation> {
    service.queued_image_sweep().unwrap().reserve(id).unwrap()
}

#[test]
fn prospective_sweep_protects_a_cpu_blocked_jobs_from_and_sidecar() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut service = service(&root);
    let runner = Arc::clone(service.local_runner.as_ref().unwrap());
    let tag = format!(
        "localhost/wrq-build/{}:{}",
        runner.instance(),
        "a".repeat(64)
    );
    fake.image_with_labels(
        &tag,
        &root,
        [
            ("wrq.managed".into(), "true".into()),
            ("wrq.component".into(), "job".into()),
            ("wrq.created".into(), "1".into()),
            ("wrq.image.runner".into(), runner.instance().into()),
        ]
        .into(),
    );
    let from = inspected_id(&fake, &tag);
    let sidecar = image(&fake, &root, "sidecar:1");
    let other = image(&fake, &root, "other:1");
    let running = image(&fake, &root, "running:1");
    fixtures::submit(
        &mut service,
        submission("running", "services: {job: {image: 'running:1'}}", ""),
        1,
    )
    .unwrap();
    assert_eq!(service.state.ledger.admit_all().len(), 1);
    service.state.jobs.get_mut("running").unwrap().phase = wrq_runner::Phase::Running;
    let compose = "services:\n  job: {build: ., depends_on: [side]}\n  side: {image: 'sidecar:1'}";
    let mut job = submission(
        "waiting",
        compose,
        &format!("ARG BASE={tag}\nFROM ${{BASE}}\n"),
    );
    job.job_file
        .push_str("\n[jobs.gate.sidecars.side]\ncpus=1\nmemory='32MiB'\n");
    fixtures::submit(&mut service, job, 2).unwrap();
    assert_eq!(service.state.ledger.admit_all(), Vec::new());
    for id in [&from, &sidecar] {
        assert!(reserve(&service, id).is_none());
    }
    reserve(&service, &other).unwrap().settle().unwrap();
    runner.sweep_images(172_800_000, &Arc::default()).unwrap();
    assert_ne!(
        fake.docker(&["image", "inspect", &from]).code,
        0,
        "legacy sweep outcome changed"
    );
    for id in [&sidecar, &other, &running] {
        assert_eq!(fake.docker(&["image", "rm", id]).code, 0);
    }
}

#[test]
fn prospective_sweep_refuses_unresolved_from_and_missing_service_images() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut service = service(&root);
    let candidate = image(&fake, &root, "candidate:1");
    for (id, compose, recipe) in [
        ("build", "services: {job: {build: .}}", "ARG UNKNOWN\nFROM $UNKNOWN\n"),
        ("service", "services: {job: {image: 'absent:1'}}", ""),
        ("dynamic", "services: {job: {image: '${IMAGE}'}}", ""),
        ("no-image", "services: {job: {}}", ""),
        ("contexts", "services: {job: {build: {context: ., additional_contexts: {external: 'docker-image://candidate:1'}}}}", "FROM scratch\n"),
        ("platform", "services: {job: {image: 'candidate:1', platform: linux/arm64}}", ""),
        ("frontend", "services: {job: {build: .}}", "# syntax=other\nFROM scratch\n"),
        ("continued-copy", "services: {job: {build: .}}", "FROM scratch\nCOPY --fr\\\nom=candidate:1 /input /output\n"),
    ] {
        fixtures::submit(&mut service, submission(id, compose, recipe), 1).unwrap();
        assert!(reserve(&service, &candidate).is_none(), "reserved with {id} queued");
        service.cancel(id, 2).unwrap();
    }
    let mut declared = submission(
        "declared",
        "services: {job: {image: 'placeholder:1'}}",
        "FROM candidate:1\n",
    );
    declared
        .job_file
        .push_str("\nimage='declared'\n[images.declared]\ndockerfile='Dockerfile'\n");
    fixtures::submit(&mut service, declared, 3).unwrap();
    let job = &service.state.jobs["declared"];
    let file = wrq_core::JobFile::parse_saved(&job.job_file).unwrap();
    let runner = service.local_runner.as_ref().unwrap();
    let version = wrq_runner::BuildInputs::declared(&job.tree, file.job(&job.name).unwrap())
        .unwrap()
        .unwrap()
        .image(runner.instance());
    fake.image(&version, &root);
    let unrelated = image(&fake, &root, "unrelated:1");
    assert!(reserve(&service, &candidate).is_none());
    reserve(&service, &unrelated).unwrap().settle().unwrap();
    for tag in [&candidate, &version, &unrelated] {
        assert_eq!(fake.docker(&["image", "rm", tag]).code, 0);
    }
}

#[test]
fn prospective_sweep_and_intake_interlock_through_settlement_and_restart() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let candidate = image(&fake, &root, "candidate:1");
    let mut coordinator = service(&root);
    let job = |id| submission(id, "services: {job: {image: 'candidate:1'}}", "");
    coordinator.recovering = Some(1);
    assert!(coordinator.queued_image_sweep().is_none());
    coordinator.recovering = None;
    let stale = coordinator.queued_image_sweep().unwrap();
    fixtures::submit(&mut coordinator, job("first"), 1).unwrap();
    assert!(stale.reserve(&candidate).unwrap().is_none());
    coordinator.cancel("first", 2).unwrap();

    let lock = coordinator.queued_image_epoch.clone();
    let guard = lock.lock().unwrap();
    let busy = fixtures::submit(&mut coordinator, job("busy"), 3).unwrap_err();
    assert!(format!("{busy:#}").contains("registering a reservation"));
    drop(guard);
    let reserved = reserve(&coordinator, &candidate).unwrap();
    assert!(reserve(&coordinator, &candidate).is_none());
    let error = fixtures::submit(&mut coordinator, job("second"), 3).unwrap_err();
    assert!(format!("{error:#}").contains("unsettled queued image sweep"));
    assert!(coordinator.state.jobs.get("second").is_none());
    reserved.settle().unwrap();
    fixtures::submit(&mut coordinator, job("second"), 4).unwrap();
    coordinator.cancel("second", 5).unwrap();
    drop(reserve(&coordinator, &candidate).unwrap());
    drop(coordinator);
    let mut restarted = service(&root);
    let error = fixtures::submit(&mut restarted, job("third"), 6).unwrap_err();
    assert!(format!("{error:#}").contains("unsettled queued image sweep"));
    assert_eq!(fake.docker(&["image", "rm", &candidate]).code, 0);
}
