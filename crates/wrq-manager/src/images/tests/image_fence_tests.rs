use crate::{base_prune_tests::ask, fixtures, image_fence::Fence, Request};
use std::fs;
use wrq_runner::MockEngine;

#[test]
fn image_fence_defers_a_late_pin_across_coordinators_and_restart() {
    let docker = MockEngine::install();
    let engine = tempfile::tempdir_in("../../tmp").unwrap();
    let state1 = tempfile::tempdir_in("../../tmp").unwrap();
    let state2 = tempfile::tempdir_in("../../tmp").unwrap();
    let mut first = fixtures::basic(state1.path()).unwrap();
    let mut second = fixtures::basic(state2.path()).unwrap();
    first.local_host = Some("test".into());
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", engine.path());
    Fence::seed_batch("request", "localhost/checker:old", "active");
    let mut pin = fixtures::container_submission("late-pin").unwrap();
    pin.archive = crate::archive_tests::archive_files(&[(
        "compose.yml",
        "services: {job: {image: 'localhost/checker:old'}}",
    )]);
    assert!(second
        .submit(&pin, 1)
        .unwrap_err()
        .to_string()
        .contains("fence"));
    assert!(first
        .submit(&pin, 1)
        .unwrap_err()
        .to_string()
        .contains("fence"));
    let config = second.state.ledger.config().clone();
    drop(second);
    let mut restarted = crate::Manager::open(
        crate::SqliteStore::open(&state2.path().join("state.sqlite")).unwrap(),
        state2.path().to_owned(),
        config,
        120_000,
    )
    .unwrap();
    assert!(restarted
        .submit(&pin, 2)
        .unwrap_err()
        .to_string()
        .contains("fence"));
    assert!(docker.calls().is_empty());
    let mut clear = Request::new("images-base-clear");
    clear.host = Some("test".into());
    clear.id = Some("request".into());
    let report = ask(&mut first, &clear).join().unwrap().image_plan.unwrap();
    assert!(report.text.contains("localhost/checker:old"));
    assert!(ask(&mut first, &clear)
        .join()
        .unwrap()
        .error
        .unwrap()
        .contains("already released"));
    restarted.submit(&pin, 3).unwrap();
}

#[test]
fn image_fence_ambiguous_blocks_opaque_but_not_model_intake() {
    let _docker = MockEngine::install();
    let engine = tempfile::tempdir_in("../../tmp").unwrap();
    let state = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", engine.path());
    Fence::seed_batch("request", "localhost/checker:old", "ambiguous");
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3,4,5,6,7]\ngeneral=[8]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = crate::Manager::open(
        crate::SqliteStore::open(&state.path().join("state.sqlite")).unwrap(),
        state.path().to_owned(),
        config,
        120_000,
    )
    .unwrap();
    assert!(coordinator
        .submit(&fixtures::container_submission("opaque").unwrap(), 20)
        .is_err());
    coordinator
        .submit(&fixtures::tla_submission().unwrap(), 21)
        .unwrap();
    coordinator.save_when_due(true, 22).unwrap();
    assert!(coordinator
        .submit(&fixtures::container_submission("opaque").unwrap(), u64::MAX)
        .is_err());
}

#[test]
fn image_fence_stale_release_cannot_clear_new_reservation() {
    let engine = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", engine.path());
    let fence = Fence::lock().unwrap();
    fence.reserve("coordinator", 1, true).unwrap();
    fence.reserve("coordinator", 1, false).unwrap();
    assert!(fence.reserve("coordinator", 1, true).is_err());
    fence.reserve("coordinator", 2, true).unwrap();
    drop(fence);
    let reopened = Fence::lock().unwrap();
    reopened.reserve("coordinator", 1, false).unwrap();
    assert!(reopened
        .check_intake()
        .unwrap_err()
        .to_string()
        .contains("live-coordinator"));
    reopened.reserve("coordinator", 2, false).unwrap();
    assert!(reopened.reserve("coordinator", 2, true).is_err());
}

#[test]
fn image_fence_refuses_unreadable_reservation() {
    let engine = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", engine.path());
    Fence::lock()
        .unwrap()
        .reserve("coordinator", 1, true)
        .unwrap();
    fs::write(engine.path().join("image-fence.sqlite"), b"").unwrap();
    assert!(Fence::lock().is_err());
}

#[test]
fn image_fence_acknowledgement_requires_the_reported_order_after_restart() {
    let engine = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", engine.path());
    let versions = ["z".into(), "a".into(), "z".into()];
    Fence::lock()
        .unwrap()
        .prune("prune", u64::MAX, &versions, || Ok(Default::default()))
        .unwrap();
    let reopened = Fence::lock().unwrap();
    assert!(reopened
        .acknowledge("prune", u64::MAX, &["a".into(), "z".into(), "z".into()])
        .is_err());
    assert!(reopened.acknowledge("prune", 1, &versions).is_err());
    assert!(reopened.check_batch().is_err());
    reopened.acknowledge("prune", u64::MAX, &versions).unwrap();
    reopened.check_batch().unwrap();
}
