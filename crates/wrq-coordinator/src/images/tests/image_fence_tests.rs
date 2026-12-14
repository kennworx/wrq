use crate::{base_prune_tests::ask, fixtures, Request};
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
    let record = engine.path().join("batch-request");
    fs::write(&record, r#"{"state":"active","versions":["localhost/checker:old"],"epoch":7,"owner":"first","at_ms":1}"#).unwrap();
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
    let mut restarted = crate::Coordinator::open(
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
    fs::write(engine.path().join("batch-request"), r#"{"state":"ambiguous","versions":["localhost/checker:old"],"epoch":7,"owner":"first","at_ms":1}"#).unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3,4,5,6,7]\ngeneral=[8]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = crate::Coordinator::open(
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
    use crate::image_fence::Fence;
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
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &fs::read(engine.path().join("live-coordinator")).unwrap()
        )
        .unwrap()["live"],
        true
    );
    reopened.reserve("coordinator", 2, false).unwrap();
    assert!(reopened.reserve("coordinator", 2, true).is_err());
}

#[test]
fn image_fence_refuses_unreadable_reservation() {
    let engine = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", engine.path());
    fs::create_dir(engine.path().join("live-coordinator")).unwrap();
    let error = crate::image_fence::Fence::lock()
        .unwrap()
        .reserve("coordinator", 1, true)
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::IsADirectory
    );
}
