use super::{renew_once, LeaseGuard};
use std::time::Duration;

#[test]
fn renewal_reuses_the_command_transport_connection() {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        for _ in 0..2 {
            let mut reader = BufReader::new(&stream);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                assert_ne!(line, "");
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\n{\"renewed\":true}")
                .unwrap();
        }
    });
    let transport = crate::http_transport::UreqTransport::new(Duration::from_secs(2));
    for _ in 0..2 {
        super::renew_with_transport(&transport, &base, "job", "/tree", "secret").unwrap();
    }
    thread.join().unwrap();
}

#[test]
fn dropping_guard_stops_renewal() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let (sent, received) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        request
            .respond(wrq_runner::test_http::Response::from_string(
                r#"{"renewed":true}"#,
            ))
            .unwrap();
        sent.send(()).unwrap();
    });
    let guard = LeaseGuard::start(
        base,
        "job".into(),
        "/tree".into(),
        "secret".into(),
        Duration::from_secs(1),
        Duration::from_secs(1),
        Duration::from_secs(1),
    );
    received.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(guard);
    thread.join().unwrap();
}

// r[verify client.foreground-lease]
#[test]
fn renewal_repeats_and_stops_on_completion() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let (sent, received) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        for _ in 0..2 {
            let request = server
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap();
            request
                .respond(wrq_runner::test_http::Response::from_string(
                    r#"{"renewed":true}"#,
                ))
                .unwrap();
            sent.send(()).unwrap();
        }
    });
    let guard = LeaseGuard::start(
        base,
        "job".into(),
        "/tree".into(),
        "secret".into(),
        Duration::from_millis(10),
        Duration::from_secs(1),
        Duration::from_secs(1),
    );
    received.recv_timeout(Duration::from_secs(2)).unwrap();
    received.recv_timeout(Duration::from_secs(2)).unwrap();
    guard.finish().unwrap();
    thread.join().unwrap();
}

#[test]
fn reconnecting_renewal_recovers_or_reports_expiry() {
    for (status, recover) in [(503, true), (503, false), (404, true), (404, false)] {
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let (sent, received) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            server
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap()
                .respond(
                    wrq_runner::test_http::Response::from_string("down").with_status_code(status),
                )
                .unwrap();
            if recover {
                server
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap()
                    .unwrap()
                    .respond(wrq_runner::test_http::Response::from_string(
                        r#"{"renewed":true}"#,
                    ))
                    .unwrap();
            }
            sent.send(()).unwrap();
        });
        let guard = LeaseGuard::start(
            base,
            "job".into(),
            "/tree".into(),
            "secret".into(),
            Duration::from_millis(10),
            Duration::from_secs(1),
            if recover {
                Duration::from_secs(1)
            } else {
                Duration::ZERO
            },
        );
        received.recv_timeout(Duration::from_secs(2)).unwrap();
        let result = guard.finish();
        if recover {
            result.unwrap();
        } else {
            let error = result.unwrap_err();
            assert!(error.is::<crate::transport::ConnectionFault>());
            assert!(error.to_string().contains("gave up after waiting 0 s"));
        }
        thread.join().unwrap();
    }
}

#[test]
fn malformed_successful_lease_response_is_not_retryable() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string("broken"))
            .unwrap();
    });
    let error = renew_once(&base, "job", "/tree", "secret", Duration::from_secs(1)).unwrap_err();
    assert!(!error.is::<crate::transport::HttpFault>());
    assert!(error.to_string().contains("could not be decoded"));
    thread.join().unwrap();
}

#[test]
fn renewal_rejects_false_and_unlisted_responses() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        for (body, status) in [
            (r#"{"renewed":false}"#, 200),
            ("denied", 403),
            ("broken", 500),
        ] {
            server
                .recv()
                .unwrap()
                .respond(
                    wrq_runner::test_http::Response::from_string(body).with_status_code(status),
                )
                .unwrap();
        }
    });
    assert!(
        renew_once(&base, "job", "/tree", "secret", Duration::from_secs(1))
            .unwrap_err()
            .to_string()
            .contains("not renewed")
    );
    assert_eq!(
        renew_once(&base, "job", "/tree", "secret", Duration::from_secs(1))
            .unwrap_err()
            .downcast_ref::<crate::transport::RemoteFault>()
            .unwrap()
            .code,
        64
    );
    assert_eq!(
        renew_once(&base, "job", "/tree", "secret", Duration::from_secs(1))
            .unwrap_err()
            .downcast_ref::<crate::transport::RemoteFault>()
            .unwrap()
            .code,
        70
    );
    thread.join().unwrap();
    assert!(renew_once(
        "http://127.0.0.1:1",
        "job",
        "/tree",
        "secret",
        Duration::from_secs(1)
    )
    .unwrap_err()
    .is::<crate::transport::HttpFault>());
    assert!(renew_once(
        "http://runner?invalid",
        "job",
        "/tree",
        "secret",
        Duration::from_secs(1)
    )
    .is_err());
}

#[test]
fn refused_lease_preserves_exec_error_message() {
    for status in [404, 409] {
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let response = wrq_manager::Response {
            version: wrq_core::PROTOCOL_VERSION,
            code: 64,
            error: Some("foreground lease does not match".into()),
            ..Default::default()
        };
        let body = serde_json::to_string(&response).unwrap();
        let thread = std::thread::spawn(move || {
            server
                .recv()
                .unwrap()
                .respond(
                    wrq_runner::test_http::Response::from_string(body).with_status_code(status),
                )
                .unwrap();
        });
        let error =
            renew_once(&base, "job", "/tree", "secret", Duration::from_secs(1)).unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<crate::transport::RemoteFault>()
                .unwrap()
                .message,
            "foreground lease does not match"
        );
        thread.join().unwrap();
    }
}

// r[verify client.foreground-lease]
#[test]
fn renews_foreground_lease_with_generated_client() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert!(request.url().contains("/api/v1/client/lease?id=job"));
        assert!(request
            .headers()
            .iter()
            .any(|header| header.field.equiv("X-Wrq-Lease") && header.value.as_str() == "secret"));
        request
            .respond(wrq_runner::test_http::Response::from_string(
                r#"{"renewed":true}"#,
            ))
            .unwrap();
    });
    renew_once(&base, "job", "/tree", "secret", Duration::from_secs(1)).unwrap();
    thread.join().unwrap();
}
