use super::*;

#[test]
fn mock_engine_serves_containers_actions_and_images_in_process() {
    let engine = MockEngine::new();
    engine.insert_container("c-1", br#"{"Id":"c-1"}"#, 0);
    engine.insert_dangling_image("sha256:deadbeef");

    let code = crate::io_runtime()
        .block_on(engine.wait_container("c-1"))
        .unwrap();
    assert_eq!(code, 0);
    assert!(crate::io_runtime()
        .block_on(engine.wait_container("missing"))
        .is_err());

    let inspected = engine
        .inspect_container("c-1", Duration::from_secs(1))
        .unwrap()
        .unwrap();
    assert_eq!(inspected, br#"{"Id":"c-1"}"#);
    assert!(engine
        .inspect_container("missing", Duration::from_secs(1))
        .unwrap()
        .is_none());

    engine
        .pause_container("c-1", Duration::from_secs(1))
        .unwrap();
    engine
        .unpause_container("c-1", Duration::from_secs(1))
        .unwrap();
    engine
        .stop_container("c-1", Some(10), Duration::from_secs(1))
        .unwrap();
    assert_eq!(
        engine.dangling_image_ids(Duration::from_secs(1)).unwrap(),
        vec!["sha256:deadbeef"]
    );
    assert!(engine
        .delete_image("sha256:deadbeef", Duration::from_secs(1))
        .unwrap());
    assert!(!engine
        .delete_image("sha256:deadbeef", Duration::from_secs(1))
        .unwrap());

    assert_eq!(
        engine.calls(),
        vec![
            "wait c-1",
            "wait missing",
            "inspect c-1",
            "inspect missing",
            "pause c-1",
            "unpause c-1",
            "stop -t 10 c-1",
            "images dangling",
            "delete_image sha256:deadbeef",
            "delete_image sha256:deadbeef",
        ]
    );
}

#[test]
fn waiters_settles_exit_via_mock_engine_without_subprocesses() {
    let engine = std::sync::Arc::new(MockEngine::new());
    engine.insert_container("cid-42", br#"{"Id":"cid-42"}"#, 137);
    let waiters = crate::engine::waiters::Waiters::default();
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    waiters.set_wake(wake_tx);
    waiters.set_engine(std::sync::Arc::clone(&engine) as std::sync::Arc<dyn ContainerEngine>);
    waiters.start("job-42", "cid-42");
    wake_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let note = waiters.notes.peek("cid-42").expect("exit note recorded");
    assert_eq!(note.code, Some(137));
    waiters.finish("job-42");
    assert_eq!(engine.calls(), vec!["wait cid-42"]);
}

#[test]
fn mock_engine_handles_list_remove_cpuset_volumes_networks_and_info() {
    let engine = MockEngine::new();
    let bound = Duration::from_secs(1);
    engine.insert_container("c1", br#"{"Id":"c1"}"#, 0);
    engine.insert_image("alpine:3.20", serde_json::json!({ "Id": "sha256:img1" }));
    engine.insert_volume("vol-1", serde_json::json!({ "Name": "vol-1" }));
    engine.insert_network("net-1", serde_json::json!({ "Id": "net-1" }));

    assert_eq!(engine.list_containers(true, bound).unwrap().len(), 1);
    engine.update_cpuset("c1", "0-3", bound).unwrap();
    assert!(engine.remove_container("c1", true, true, bound).unwrap());
    assert!(!engine.remove_container("c1", true, true, bound).unwrap());
    assert_eq!(engine.list_images(bound).unwrap().len(), 1);
    assert!(engine
        .inspect_image("alpine:3.20", bound)
        .unwrap()
        .is_some());
    assert_eq!(engine.list_volumes(bound).unwrap().len(), 1);
    assert!(engine.remove_volume("vol-1", false, bound).unwrap());
    assert_eq!(engine.list_networks(bound).unwrap().len(), 1);
    assert!(engine.remove_network("net-1", bound).unwrap());
    assert_eq!(engine.daemon_info(bound).unwrap()["OSType"], "linux");
    engine.set_daemon_info(serde_json::json!({ "OSType": "linux", "Architecture": "arm64" }));
    assert_eq!(engine.daemon_info(bound).unwrap()["Architecture"], "arm64");

    engine.insert_container("log-c", br#"{"Id":"log-c"}"#, 0);
    engine.insert_logs("log-c", "stdout", b"framed-bytes".to_vec());
    let (status, body) = engine
        .container_logs("log-c", "stdout", None, bound)
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(body, b"framed-bytes");
    let (missing_status, _) = engine
        .container_logs("no-such", "stdout", None, bound)
        .unwrap();
    assert_eq!(missing_status, 404);

    let guard = MockEngine::install();
    assert!(active_engine().is_some());
    assert!(test_engine().is_some());
    assert!(guard.calls().is_empty());
    drop(guard);
    assert!(test_engine().is_none());
}

#[test]
fn socket_engine_covers_all_endpoints_and_error_paths() {
    let server = crate::MockSocketServer::start();
    let engine = SocketEngine::new(server.socket().to_path_buf());
    let bound = Duration::from_secs(5);

    let created = server.docker(&["create", "--name", "c-1", "alpine:3.20"]);
    assert_eq!(created.code, 0);
    let cid = created.text().trim().to_owned();
    server.insert_dangling_image("sha256:dang1");
    server.insert_image(
        "img-1",
        serde_json::json!({ "Id": "sha256:img1", "RepoTags": ["repo:v1"] }),
    );
    server.insert_volume(
        "vol-1",
        serde_json::json!({ "Name": "vol-1", "Labels": {} }),
    );
    server.insert_network(
        "net-1",
        serde_json::json!({ "Id": "net-1", "Name": "net-1" }),
    );
    server.insert_logs(&cid, "stdout", b"hello\n".to_vec());

    assert_eq!(engine.list_containers(true, bound).unwrap().len(), 1);
    assert_eq!(engine.list_containers(false, bound).unwrap().len(), 1);
    assert!(engine.inspect_container(&cid, bound).unwrap().is_some());
    assert!(engine
        .inspect_container("missing", bound)
        .unwrap()
        .is_none());
    engine.update_cpuset(&cid, "0-1", bound).unwrap();
    engine
        .update_resources(&cid, "0-1", 1_000_000_000, bound)
        .unwrap();
    engine.pause_container(&cid, bound).unwrap();
    engine.unpause_container(&cid, bound).unwrap();
    engine.stop_container(&cid, Some(1), bound).unwrap();
    engine.stop_container(&cid, None, bound).unwrap();
    assert_eq!(
        crate::io_runtime()
            .block_on(engine.wait_container(&cid))
            .unwrap(),
        143
    );
    assert_eq!(
        engine
            .container_logs(&cid, "stdout", Some(0), bound)
            .unwrap()
            .0,
        200
    );
    assert!(engine.copy_from_container(&cid, "/missing", bound).is_err());

    let mut tar_buf = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(2);
    header.set_cksum();
    tar_buf
        .append_data(&mut header, "hi.txt", &b"hi"[..])
        .unwrap();
    let tar_bytes = tar_buf.into_inner().unwrap();
    engine
        .copy_to_container(&cid, "/tmp", &tar_bytes, bound)
        .unwrap();
    assert!(engine
        .copy_from_container(&cid, "/tmp/hi.txt", bound)
        .is_ok());
    // Exercise streaming container logs and streaming host-path upload before removal.
    let (log_status, mut log_reader) = engine
        .container_logs_stream(&cid, "stdout", Some(0), bound)
        .unwrap();
    assert_eq!(log_status, 200);
    let mut log_buf = Vec::new();
    std::io::Read::read_to_end(&mut log_reader, &mut log_buf).unwrap();

    let upload_dir = tempfile::tempdir_in("../../tmp").unwrap();
    let upload_file = upload_dir.path().join("payload.bin");
    std::fs::write(&upload_file, vec![0x42_u8; 200 * 1024]).unwrap();
    assert!(engine
        .copy_host_path_to_container(
            &cid,
            upload_file.to_str().unwrap(),
            "/tmp/payload.bin",
            bound,
        )
        .is_ok());
    assert!(engine
        .copy_host_path_to_container(&cid, "/nonexistent/wrq-upload-test", "/tmp/x", bound)
        .is_err());
    assert!(engine.container_diff(&cid, bound).is_ok());

    assert!(engine.remove_container(&cid, true, true, bound).unwrap());
    assert!(!engine.remove_container(&cid, true, true, bound).unwrap());

    assert_eq!(
        engine.dangling_image_ids(bound).unwrap(),
        vec!["sha256:dang1"]
    );
    assert!(!engine.list_images(bound).unwrap().is_empty());
    assert!(engine
        .inspect_image("sha256:img1", bound)
        .unwrap()
        .is_some());
    assert!(engine
        .inspect_image("missing-img", bound)
        .unwrap()
        .is_none());
    engine.tag_image("sha256:img1", "repo:v2", bound).unwrap();
    engine.tag_image("sha256:img1", "plainrepo", bound).unwrap();
    engine.prune_dangling_images("24h", bound).unwrap();
    assert!(engine.delete_image("sha256:img1", bound).is_err());
    server.insert_dangling_image("sha256:dang2");
    assert!(engine.delete_image("sha256:dang2", bound).unwrap());
    assert!(!engine.delete_image("sha256:dang2", bound).unwrap());

    let mut labels = BTreeMap::new();
    labels.insert("k".to_owned(), "v".to_owned());
    assert!(engine.create_volume("vol-2", &labels, bound).is_ok());
    assert!(engine.inspect_volume("vol-2", bound).unwrap().is_some());
    assert!(engine
        .inspect_volume("missing-vol", bound)
        .unwrap()
        .is_none());
    assert!(!engine.list_volumes(bound).unwrap().is_empty());
    assert!(engine.remove_volume("vol-2", true, bound).unwrap());
    assert!(!engine.remove_volume("vol-2", true, bound).unwrap());

    assert_eq!(engine.list_networks(bound).unwrap().len(), 1);
    assert!(engine.remove_network("net-1", bound).unwrap());
    assert!(!engine.remove_network("net-1", bound).unwrap());

    assert_eq!(engine.daemon_info(bound).unwrap()["OSType"], "linux");
    assert!(check_status(StatusCode::INTERNAL_SERVER_ERROR, b"boom", "op").is_err());
    assert!(parse_json_array(StatusCode::INTERNAL_SERVER_ERROR, b"err", "op").is_err());
    assert!(parse_json_array(StatusCode::OK, b"not-json", "op").is_err());
    // Exercise default build_image_streaming fallback and CLI-shim methods.
    let mut lines = Vec::new();
    let _ = engine.build_image_streaming(&["build".into()], &[], bound, &mut |l| {
        lines.push(l.to_owned());
    });
    let _ = engine.build_image(&["build".into()], &[], bound);
    let _ = engine.create_container(&["create".into()], bound);
    let _ = engine.start_attach("missing", bound);
    let _ = engine.container_diff("missing", bound);
}

#[test]
fn socket_engine_copy_from_container_stream_exceeds_128_mib_and_handles_errors() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let sock = dir.path().join("stream.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let total_bytes: usize = 130 * 1024 * 1024;
    let server = std::thread::spawn(move || {
        // 1. Stream 130 MiB (> 128 MiB MAX_SOCKET_RESPONSE_BYTES).
        let (mut s, _) = listener.accept().unwrap();
        let mut req_buf = [0_u8; 512];
        let _ = s.read(&mut req_buf);
        write!(
            s,
            "HTTP/1.1 200 OK\r\nContent-Length: {total_bytes}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let chunk = vec![0x5a_u8; 1024 * 1024];
        for _ in 0..130 {
            s.write_all(&chunk).unwrap();
        }
        drop(s);

        // 2. 404 Not Found.
        let (mut s, _) = listener.accept().unwrap();
        let _ = s.read(&mut req_buf);
        s.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 7\r\nConnection: close\r\n\r\nmissing",
        )
        .unwrap();
        drop(s);

        // 3. 500 Internal Server Error.
        let (mut s, _) = listener.accept().unwrap();
        let _ = s.read(&mut req_buf);
        s.write_all(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nboom",
        )
        .unwrap();
        drop(s);

        // 4. Stalled body -> stream timeout.
        let (mut s, _) = listener.accept().unwrap();
        let _ = s.read(&mut req_buf);
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nabc")
            .unwrap();
        let _ = s.read(&mut req_buf);
        drop(s);

        // 5. Truncated body -> socket body error.
        let (mut s, _) = listener.accept().unwrap();
        let _ = s.read(&mut req_buf);
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nabc")
            .unwrap();
        drop(s);
    });

    let engine = SocketEngine::new(sock);
    let mut reader = engine
        .copy_from_container_stream("cid", "/job/state", Duration::from_secs(10))
        .unwrap();
    let mut sink = [0_u8; 64 * 1024];
    let mut read_total = 0_usize;
    loop {
        let n = reader.read(&mut sink).unwrap();
        if n == 0 {
            break;
        }
        assert!(sink[..n].iter().all(|&b| b == 0x5a));
        read_total += n;
    }
    assert_eq!(read_total, total_bytes);

    let err_404 = engine
        .copy_from_container_stream("cid", "/missing", Duration::from_secs(5))
        .err()
        .unwrap();
    assert_eq!(err_404.kind(), std::io::ErrorKind::NotFound);

    let err_500 = engine
        .copy_from_container_stream("cid", "/boom", Duration::from_secs(5))
        .err()
        .unwrap();
    assert!(err_500.to_string().contains("boom"), "{err_500}");

    let mut stalled = engine
        .copy_from_container_stream("cid", "/stalled", Duration::from_millis(80))
        .unwrap();
    let mut tmp = Vec::new();
    let err_timeout = stalled.read_to_end(&mut tmp).unwrap_err();
    assert_eq!(err_timeout.kind(), std::io::ErrorKind::TimedOut);
    drop(stalled);

    let mut truncated = engine
        .copy_from_container_stream("cid", "/truncated", Duration::from_secs(5))
        .unwrap();
    tmp.clear();
    assert!(truncated.read_to_end(&mut tmp).is_err());

    server.join().unwrap();
}

#[test]
fn channel_writer_and_put_stream_cover_error_and_body_paths() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;

    // ChannelWriter empty flush + BrokenPipe when receiver is dropped.
    let (tx, rx) = tokio::sync::mpsc::channel(2);
    let mut writer = ChannelWriter::new(tx);
    writer.flush().unwrap();
    drop(rx);
    writer.write_all(b"hello").unwrap();
    assert_eq!(
        writer.flush().unwrap_err().kind(),
        std::io::ErrorKind::BrokenPipe
    );

    // put_stream with non-empty error body + request_stream with malformed HTTP response.
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let sock = dir.path().join("put.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        // 1. PUT returning 500 with body.
        let (mut s, _) = listener.accept().unwrap();
        let mut buf = [0_u8; 512];
        let _ = s.read(&mut buf);
        s.write_all(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 9\r\nConnection: close\r\n\r\nput-error",
        )
        .unwrap();
        drop(s);

        // 2. Malformed HTTP response -> request_stream error.
        let (mut s, _) = listener.accept().unwrap();
        let _ = s.read(&mut buf);
        s.write_all(b"NOT-HTTP\r\n\r\n").unwrap();
        drop(s);
    });

    let upload_file = dir.path().join("small.txt");
    std::fs::write(&upload_file, b"hi").unwrap();
    let engine = SocketEngine::new(sock);
    let err = engine
        .copy_host_path_to_container(
            "cid",
            upload_file.to_str().unwrap(),
            "/tmp/small.txt",
            Duration::from_secs(5),
        )
        .unwrap_err();
    assert!(err.to_string().contains("put-error"), "{err}");

    assert!(engine
        .copy_from_container_stream("cid", "/bad-http", Duration::from_secs(5))
        .is_err());

    server.join().unwrap();
}

#[test]
fn socket_engine_streams_multi_chunk_upload_and_download() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixListener;

    // 300 KiB exceeds 4x the 64 KiB ChannelWriter chunk size, forcing multi-chunk streaming.
    let payload: Vec<u8> = (0..(300 * 1024))
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let src_file = dir.path().join("big.bin");
    std::fs::write(&src_file, &payload).unwrap();

    let sock = dir.path().join("multi.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let expected_upload = payload.clone();
    let download_payload = payload.clone();
    let server = std::thread::spawn(move || {
        // 1. PUT /containers/cid/archive — read chunked request body and verify >1 chunks + exact bytes.
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).unwrap();
            if n == 0 || line == "\r\n" {
                break;
            }
        }
        let mut tar_body = Vec::new();
        let mut chunk_count = 0usize;
        loop {
            line.clear();
            reader.read_line(&mut line).unwrap();
            let size = usize::from_str_radix(line.trim(), 16).unwrap();
            if size == 0 {
                line.clear();
                let _ = reader.read_line(&mut line);
                break;
            }
            chunk_count += 1;
            let mut chunk = vec![0u8; size];
            reader.read_exact(&mut chunk).unwrap();
            tar_body.extend_from_slice(&chunk);
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf).unwrap();
        }
        assert!(
            chunk_count > 1,
            "expected multi-chunk upload, got {chunk_count}"
        );
        let mut archive = tar::Archive::new(std::io::Cursor::new(tar_body));
        let mut entry = archive.entries().unwrap().next().unwrap().unwrap();
        let mut extracted = Vec::new();
        entry.read_to_end(&mut extracted).unwrap();
        assert_eq!(extracted, expected_upload);
        let mut stream = reader.into_inner();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        drop(stream);

        // 2. GET /containers/cid/archive — stream a 300 KiB tar back in 32 KiB HTTP chunks.
        let (mut s, _) = listener.accept().unwrap();
        let mut req_buf = [0u8; 512];
        let _ = s.read(&mut req_buf);
        let mut tar_out = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_out);
            let mut dir_hdr = tar::Header::new_gnu();
            dir_hdr.set_entry_type(tar::EntryType::Directory);
            dir_hdr.set_size(0);
            dir_hdr.set_mode(0o755);
            builder.append_data(&mut dir_hdr, "dir/", &[][..]).unwrap();
            let mut header = tar::Header::new_gnu();
            header.set_size(download_payload.len() as u64);
            header.set_mode(0o644);
            builder
                .append_data(&mut header, "dir/big.bin", download_payload.as_slice())
                .unwrap();
            builder.finish().unwrap();
        }
        s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
            .unwrap();
        for piece in tar_out.chunks(32 * 1024) {
            write!(s, "{:x}\r\n", piece.len()).unwrap();
            s.write_all(piece).unwrap();
            s.write_all(b"\r\n").unwrap();
        }
        s.write_all(b"0\r\n\r\n").unwrap();
        drop(s);
    });

    let engine = Arc::new(SocketEngine::new(sock));
    engine
        .copy_host_path_to_container(
            "cid",
            src_file.to_str().unwrap(),
            "/in/big.bin",
            Duration::from_secs(5),
        )
        .unwrap();

    let dst_dir = dir.path().join("downloaded");
    with_engine(Arc::clone(&engine), || {
        crate::docker::command_within(
            Duration::from_secs(5),
            &[
                "cp".to_owned(),
                "cid:/in/dir".to_owned(),
                dst_dir.to_str().unwrap().to_owned(),
            ],
        )
        .unwrap();
    });
    assert_eq!(std::fs::read(dst_dir.join("big.bin")).unwrap(), payload);

    server.join().unwrap();
}
