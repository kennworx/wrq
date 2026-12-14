//! Real HTTP requests with the socket deadline scaled down in this test process.
use std::{cell::Cell, io, thread, time::Duration};
use wrq_coordinator::{Request, Response};

thread_local! {
    static ACCELERATE: Cell<bool> = const { Cell::new(false) };
}

pub(crate) const TICK: Duration = Duration::from_millis(25);

pub(crate) fn scale(timeout: Duration) -> Duration {
    if ACCELERATE.get() {
        timeout / 40
    } else {
        timeout
    }
}

pub(crate) fn enable() {
    // Nextest runs each test in its own process. Keep the setting on this thread;
    // a lease renewal shares the agent already constructed by the caller.
    ACCELERATE.set(true);
    std::env::remove_var("WRQ_CALL_SECS");
    std::env::set_var("WRQ_RECONNECT_SECS", "0");
}

pub(crate) fn configured(base: &str) -> tempfile::TempDir {
    let config = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(config.path().join("wrq")).unwrap();
    std::fs::write(
        config.path().join("wrq/config.toml"),
        format!("url = {base:?}\n"),
    )
    .unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    config
}

pub(crate) fn slow_reply(path: &str, body: impl Into<Vec<u8>>, client: impl FnOnce(&str)) {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let (path, body) = (path.to_owned(), body.into());
    let serving = thread::spawn(move || {
        let mut request = server
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(request.url().split('?').next(), Some(path.as_str()));
        io::copy(request.as_reader(), &mut io::sink()).unwrap();
        wrq_runner::clock::sleep_blocking(TICK * 13);
        request
            .respond(wrq_runner::test_http::Response::from_data(body))
            .unwrap();
    });
    client(&base);
    serving.join().unwrap();
}

#[test]
fn checksum_version_reads_keep_time_to_hash_the_runner_binary() {
    enable();
    for verb in ["version", "versions"] {
        let reply = Response {
            version: wrq_core::PROTOCOL_VERSION,
            runner_version: Some("runner-test".into()),
            runner_sha256: Some("a".repeat(64)),
            ..Response::default()
        };
        slow_reply(
            &format!("/api/v1/client/{verb}"),
            serde_json::to_vec(&reply).unwrap(),
            |base| {
                let _config = configured(base);
                let got = crate::transport::call(&Request::new(verb)).unwrap();
                assert_eq!(got.runner_sha256, reply.runner_sha256);
            },
        );
    }
}

#[test]
fn heavy_reads_and_controls_can_reply_after_the_ordinary_deadline() {
    enable();
    let reply = Response {
        version: wrq_core::PROTOCOL_VERSION,
        ..Response::default()
    };
    for verb in ["status", "reload", "resume", "cancel-all", "submit-from"] {
        slow_reply(
            &format!("/api/v1/client/{verb}"),
            serde_json::to_vec(&reply).unwrap(),
            |base| {
                let _config = configured(base);
                let mut request = Request::new(verb);
                if matches!(verb, "resume" | "submit-from") {
                    request.id = Some("job".into());
                }
                let got = crate::transport::call(&request).unwrap();
                assert_eq!(got.version, reply.version);
            },
        );
    }
}

#[test]
fn runner_update_action_can_verify_a_slow_forge_reply() {
    enable();
    slow_reply(
        "/api/v1/client/update",
        r#"{"message":"checked"}"#,
        |base| {
            let _config = configured(base);
            let mut out = Vec::new();
            let code = crate::update::run(
                Some(&crate::cli::UpdateCommand::Check),
                false,
                &mut out,
                &std::sync::atomic::AtomicBool::new(false),
            )
            .unwrap();
            assert_eq!(code, 0);
            assert_eq!(out, b"checked\n");
        },
    );
}
