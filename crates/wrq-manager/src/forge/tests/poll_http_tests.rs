use std::{path::Path, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

/// Serve three polls on exactly one socket. A new connection fails immediately;
/// the deadline also covers a missing request or an incomplete header.
pub(super) fn check_keep_alive<F: Fn()>(
    auth: &'static str,
    body: &'static str,
    requests_per_poll: usize,
    conditional: bool,
    configure: impl FnOnce(&str, &Path) -> F,
) {
    let file = tempfile::NamedTempFile::new_in("../../tmp").unwrap();
    let path = file.path().canonicalize().unwrap();
    std::fs::write(&path, "first").unwrap();
    let listener = wrq_runner::block_on_io(TcpListener::bind("127.0.0.1:0")).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let poll = configure(&base, &path);
    let server = wrq_runner::io_runtime().spawn(async move {
        tokio::time::timeout(Duration::from_secs(3), async move {
            let (stream, _) = listener.accept().await.unwrap();
            drop(listener);
            let mut socket = BufReader::new(stream);
            let fresh = format!(
                "HTTP/1.1 200 OK\r\nETag: \"jobs\"\r\nSet-Cookie: session=first; Path=/\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let mut request = String::new();
            for (token, cached) in [("first", false), ("first", conditional), ("second", false)] {
                let expected = format!("\r\n{auth}{token}\r\n");
                let response = if cached {
                    "HTTP/1.1 304 Not Modified\r\n\r\n"
                } else {
                    &fresh
                };
                for _ in 0..requests_per_poll {
                    request.clear();
                    while !request.ends_with("\r\n\r\n") {
                        assert_ne!(socket.read_line(&mut request).await.unwrap(), 0);
                    }
                    request.make_ascii_lowercase();
                    assert!(request.contains(&expected));
                    assert!(!request.contains("\r\ncookie:"));
                    assert_eq!(request.contains("\r\nif-none-match: \"jobs\"\r\n"), cached);
                    socket
                        .get_mut()
                        .write_all(response.as_bytes())
                        .await
                        .unwrap();
                }
            }
        })
        .await
        .expect("forge did not finish its requests on one connection");
    });
    poll();
    poll();
    std::fs::write(&path, "second").unwrap();
    poll();
    wrq_runner::block_on_io(server).unwrap();
}
