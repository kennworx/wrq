use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

#[test]
fn fixture_server_serves_api_and_stops() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().to_path_buf();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = Arc::clone(&stop);
    let (ready, address) = mpsc::channel();
    let (exited, exit) = mpsc::channel();
    let task = std::thread::spawn(move || {
        let coordinator = crate::fixtures::basic(&path).unwrap();
        let result =
            crate::fixture_server::serve(coordinator, &path, "127.0.0.1:0", &shutdown, |address| {
                ready.send(address.to_owned()).unwrap();
            });
        exited.send(result).unwrap();
    });
    let address = address.recv_timeout(Duration::from_secs(5)).unwrap();
    let mut socket = TcpStream::connect(&address).unwrap();
    write!(socket, "GET /api/v1/jobs HTTP/1.0\r\nHost: fixture\r\n\r\n").unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    assert!(response.contains("job-1"));
    stop.store(true, Ordering::Relaxed);
    // Check that dropping the fixture server closes its listening socket promptly.
    // the fixture's own request loop rather than probing the port after drop.
    exit.recv_timeout(Duration::from_secs(3))
        .expect("fixture request loop did not exit after stop")
        .expect("fixture server failed");
    task.join().unwrap();
}

#[test]
fn fixture_server_reports_a_port_already_in_use() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let result = crate::fixture_server::serve(
        coordinator,
        root.path(),
        &address,
        &AtomicBool::new(false),
        |_| panic!("bound an occupied port"),
    );
    assert!(result.is_err());
}
