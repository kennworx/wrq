#![expect(clippy::unwrap_used, reason = "fixture failures carry their call site")]

use super::*;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixListener;

fn serve_http_once(listener: &UnixListener, status: &str, body: &str) -> String {
    let (mut stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    reader.read_line(&mut request_line).unwrap();
    let mut content_len = 0_usize;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        if header == "\r\n" || header.is_empty() {
            break;
        }
        if let Some((name, val)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_len = val.trim().parse().unwrap_or(0);
            }
        }
    }
    if content_len > 0 {
        let mut sink = vec![0_u8; content_len];
        std::io::Read::read_exact(&mut reader, &mut sink).unwrap();
    }
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).unwrap();
    request_line
}

#[test]
fn pod_create_and_remove_persist_and_clear_marker() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let sock = dir.path().join("engine.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    std::env::set_var("WRQ_CONTAINER_SOCKET", &sock);
    let server = std::thread::spawn(move || {
        assert!(
            serve_http_once(&listener, "201 Created", r#"{"Id":"pod-1"}"#)
                .starts_with("POST /v5.0.0/libpod/pods/create ")
        );
        assert!(serve_http_once(
            &listener,
            "200 OK",
            r#"{"CgroupPath":"/user.slice/libpod-pod-1.slice"}"#,
        )
        .starts_with("GET /v5.0.0/libpod/pods/wrqquota-test/json "));
        assert!(
            serve_http_once(&listener, "500 Internal Server Error", "busy")
                .starts_with("DELETE /v5.0.0/libpod/pods/wrqquota-test?force=true ")
        );
        assert!(serve_http_once(&listener, "204 No Content", "")
            .starts_with("DELETE /v5.0.0/libpod/pods/wrqquota-test?force=true "));
    });

    let cgroup = create(dir.path(), "wrqquota-test", 4, 8_589_934_592)
        .unwrap()
        .unwrap();
    assert_eq!(cgroup, "/user.slice/libpod-pod-1.slice");
    assert_eq!(
        parent(dir.path()).unwrap().as_deref(),
        Some(cgroup.as_str())
    );

    let removals = Removals::default();
    assert!(!removals
        .remove(dir.path(), "job", "wrqquota-test", Some(&sock))
        .unwrap());
    assert!(dir.path().join(MARKER).exists());
    assert!(removals
        .remove(dir.path(), "job", "wrqquota-test", Some(&sock))
        .unwrap());
    assert!(!dir.path().join(MARKER).exists());
    server.join().unwrap();
    std::env::remove_var("WRQ_CONTAINER_SOCKET");
}

#[test]
fn docker_404_on_pod_create_clears_marker_and_returns_none() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let sock = dir.path().join("engine.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    std::env::set_var("WRQ_CONTAINER_SOCKET", &sock);
    let server = std::thread::spawn(move || {
        serve_http_once(&listener, "404 Not Found", "not found");
    });

    assert_eq!(create(dir.path(), "wrqquota-test", 4, 1024).unwrap(), None);
    assert!(!dir.path().join(MARKER).exists());
    server.join().unwrap();
    std::env::remove_var("WRQ_CONTAINER_SOCKET");
}

#[test]
fn quota_reaper_defers_an_unreadable_marker_without_discarding_it() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let attempt = runner.directory("job");
    fs::create_dir(&attempt).unwrap();
    fs::write(attempt.join(MARKER), [0xff]).unwrap();
    runner.queue_cpu_quota_removal("job").unwrap();
    runner.reap_cpu_quotas();
    assert!(!runner.quota_removals.due("job"));
    runner.reap_cpu_quotas();
    assert_eq!(
        runner.quota_removals.backoff.lock().unwrap()["job"].1,
        Duration::from_secs(1)
    );
    assert!(attempt.join(MARKER).exists());
}

#[test]
fn quota_marker_read_errors_are_not_treated_as_absence() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(dir.path().join(MARKER), [0xff]).unwrap();
    assert_eq!(
        parent(dir.path()).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn interrupted_quota_marker_is_not_visible_to_recovery() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let sock = dir.path().join("engine.sock");
    fs::write(&sock, b"").unwrap();
    std::env::set_var("WRQ_CONTAINER_SOCKET", &sock);
    // An interrupted write has left only staging state. Make it unwritable for another create.
    let staging = dir.path().join("cpu-quota-slice.new");
    fs::create_dir(&staging).unwrap();
    fs::write(staging.join("partial"), b"wrqquota").unwrap();
    assert!(create(dir.path(), "wrqquota-test", 8, 1024).is_err());
    assert_eq!(parent(dir.path()).unwrap(), None);
    assert!(Removals::default()
        .remove(dir.path(), "job", "wrqquota-test", None)
        .unwrap());
    std::env::remove_var("WRQ_CONTAINER_SOCKET");
}

#[test]
fn saved_cpu_quota_can_be_retired_without_the_socket() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(dir.path().join(MARKER), "wrqquota-test").unwrap();
    assert!(Removals::default()
        .remove(dir.path(), "job", "wrqquota-test", None)
        .unwrap());
    assert_eq!(parent(dir.path()).unwrap(), None);
}

#[test]
fn removal_cannot_target_a_pod_from_another_attempt() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(dir.path().join(MARKER), "wrqquota-other").unwrap();
    let socket = dir.path().join("not-a-socket");
    let error = Removals::default()
        .remove(dir.path(), "job", "wrqquota-test", Some(&socket))
        .unwrap_err();
    assert!(error.to_string().contains("unexpected CPU quota pod"));
}

#[test]
fn defer_doubles_backoff_and_set_compose_parent_updates_services() {
    let removals = Removals::default();
    assert_eq!(removals.defer("job"), Duration::from_secs(1));
    assert_eq!(removals.defer("job"), Duration::from_secs(2));

    let mut doc: serde_norway::Value =
        serde_norway::from_str("services:\n  job:\n    image: alpine\n").unwrap();
    set_compose_parent(&mut doc, "/user.slice/pod.slice");
    assert_eq!(
        doc["services"]["job"]["cgroup_parent"],
        serde_norway::Value::String("/user.slice/pod.slice".into())
    );
    let mut empty: serde_norway::Value = serde_norway::from_str("{}").unwrap();
    set_compose_parent(&mut empty, "/user.slice/pod.slice");
}
