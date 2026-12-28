use crate::http_tls::{agent_builder, store_loads, tls_config, TlsStream};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
};
use ureq::ReadWrite;

#[test]
fn system_store_is_lazy_and_shared_between_agents() {
    assert_eq!(store_loads(), 0);
    let first = agent_builder().build();
    let second = agent_builder().build();
    assert_eq!(store_loads(), 0);
    let plain = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", plain.server_addr());
    let http = std::thread::spawn(move || {
        plain
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::empty(200))
            .unwrap();
    });
    first.get(&url).call().unwrap();
    http.join().unwrap();
    assert_eq!(store_loads(), 0);
    std::env::set_var(
        "SSL_CERT_FILE",
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls/ca.pem"),
    );
    let trusted = tls_server(
        include_bytes!("../../../tests/fixtures/tls/server.der"),
        include_bytes!("../../../tests/fixtures/tls/server-key.der"),
        2,
        true,
    );
    for agent in [&first, &second] {
        assert_eq!(
            agent.get(&trusted.0).call().unwrap().into_string().unwrap(),
            "trusted"
        );
        assert_eq!(store_loads(), 1);
    }
    trusted.1.join().unwrap();
    let untrusted = tls_server(
        include_bytes!("../../../tests/fixtures/tls/untrusted.der"),
        include_bytes!("../../../tests/fixtures/tls/untrusted-key.der"),
        1,
        false,
    );
    let error = first.get(&untrusted.0).call().unwrap_err().to_string();
    assert!(error.contains("UnknownIssuer"), "{error}");
    assert_eq!(store_loads(), 1);
    untrusted.1.join().unwrap();
    std::env::remove_var("SSL_CERT_FILE");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (server, _) = listener.accept().unwrap();
    drop(server);
    let session =
        rustls::ClientConnection::new(tls_config().0.clone(), "localhost".try_into().unwrap())
            .unwrap();
    let mut stream = TlsStream(rustls::StreamOwned::new(session, Box::new(client)));
    assert!(stream.socket().is_some());
    assert_eq!(format!("{stream:?}"), "TlsStream");
    let _read = stream.read(&mut [0; 8]);
    let _write = stream.write(b"data");
    let _flush = stream.flush();
}

fn tls_server(
    cert: &'static [u8],
    key: &'static [u8],
    connections: usize,
    trusted: bool,
) -> (String, std::thread::JoinHandle<()>) {
    let config = rustls::ServerConfig::builder_with_provider(
        rustls::crypto::ring::default_provider().into(),
    )
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.to_vec().into()],
        rustls::pki_types::PrivateKeyDer::Pkcs8(key.to_vec().into()),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let thread = std::thread::spawn(move || {
        for _ in 0..connections {
            let (socket, _) = listener.accept().unwrap();
            let session = rustls::ServerConnection::new(Arc::new(config.clone())).unwrap();
            let mut tls = rustls::StreamOwned::new(session, socket);
            let mut request = [0; 4096];
            let result = tls.read(&mut request);
            if trusted {
                let count = result.unwrap();
                assert!(request[..count].starts_with(b"GET / HTTP/1.1\r\n"));
                tls.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\ntrusted",
                )
                .unwrap();
                tls.flush().unwrap();
            } else {
                result.unwrap_err();
            }
        }
    });
    (format!("https://localhost:{port}/"), thread)
}
