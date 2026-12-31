use crate::{fleet_restart::FleetAction, http::HttpServer};
use std::sync::{mpsc, Weak};

#[test]
fn restart_distinguishes_a_full_queue_from_a_stopped_coordinator() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let http = HttpServer::bind("127.0.0.1:0", dir.path(), "local").unwrap();
    let context = http.client_list_context();
    let (reply, _receive) = mpsc::sync_channel(1);
    while context
        .fleet_action
        .try_send((FleetAction::CancelRestart, reply.clone()))
        .is_ok()
    {}
    let restart = || {
        context
            .handle_restart_command("restart", Weak::new())
            .unwrap_err()
            .to_string()
    };
    assert_eq!(restart(), "a restart request is already queued");
    drop(http);
    assert_eq!(restart(), "coordinator is stopping");
}

#[test]
fn cancel_restart_reports_shutdown_after_the_request_was_accepted() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut http = HttpServer::bind("127.0.0.1:0", dir.path(), "local").unwrap();
    let context = http.client_list_context();
    let wake = http.take_wake();
    std::thread::scope(|scope| {
        let request = scope.spawn(|| context.handle_restart_command("cancel-restart", Weak::new()));
        wake.recv().unwrap();
        drop(http);
        let error = request.join().unwrap().unwrap_err();
        assert_eq!(error.to_string(), "coordinator stopped before replying");
    });
}
