use super::*;
use crate::SqliteStore;
use std::thread;

fn fixture() -> (tempfile::TempDir, HttpServer, Coordinator<SqliteStore>) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    // Nextest isolates the environment of each case.
    std::env::set_var("WRQ_VERSION", "1.0.0");
    let store = crate::update_apply::public_tests::fixture(&root, crate::LEDGER_SCHEMA);
    let mut config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let (_forge_root, _forge, mut update) = crate::update_check::tests::fixture();
    update.autoupdate = true;
    config.update = Some(update);
    let mut coordinator = Coordinator::open(store, root.clone(), config, 0).unwrap();
    let mut http = HttpServer::bind("127.0.0.1:0", &root, "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    (dir, http, coordinator)
}

#[test]
fn update_hold_status_is_public_without_disclosing_config_credentials() {
    let (_dir, http, coordinator) = fixture();
    let context = &http.context;
    let command = |verb: &str| {
        context
            .update_command(
                serde_json::from_value(serde_json::json!({"verb": verb})).unwrap(),
                std::sync::Weak::new(),
            )
            .unwrap()
    };
    command("hold");
    let status = context
        .update_status::<wrq_api::types::UpdateStatus>(None)
        .unwrap();
    assert_eq!(status.autoupdate_status.as_deref(), Some("held"));
    let page = config_view(&coordinator.state, context);
    assert_eq!(page["config"]["autoupdate"], true);
    assert_eq!(page["config"]["autoupdate_max_failures"], 3);
    assert!(page["config"].get("update").is_none());
    command("unhold");
    assert!(
        !context
            .update_status::<wrq_api::types::UpdateStatus>(None)
            .unwrap()
            .held
    );
}

fn apply(context: &ContextData) -> String {
    let input = serde_json::from_str(r#"{"verb":"apply"}"#).unwrap();
    context
        .update_command(input, std::sync::Weak::new())
        .unwrap_err()
        .to_string()
}

#[test]
fn update_switch_refuses_a_full_queue() {
    let (_dir, http, _coordinator) = fixture();
    let prepared = crate::PreparedApply::prepare(&http.context.root, None, false).unwrap();
    let (reply, _receive) = mpsc::sync_channel(1);
    assert!(http
        .context
        .update_switch
        .try_send((prepared, reply, std::sync::Weak::new()))
        .is_ok());
    assert_eq!(apply(&http.context), "an update switch is already queued");
}

#[test]
fn update_switch_reports_shutdown_before_and_after_enqueue() {
    let (_dir, mut http, _coordinator) = fixture();
    let wake = http.take_wake();
    let context = Arc::clone(&http.context);
    thread::scope(|scope| {
        let pending = scope.spawn(|| apply(&context));
        wake.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(http);
        assert_eq!(
            pending.join().unwrap(),
            "runner stopped before replying; check update status"
        );
    });
    assert_eq!(apply(&context), "runner is stopping");
}
