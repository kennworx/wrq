#[test]
fn direct_client_series_preserves_levels_validation_and_legacy_wire() {
    use crate::{
        store_tests::{level, run},
        Store as _,
    };

    let (fixture, address) = fixture();
    let levels = vec![level(1), level(3), level(7)];
    let stored = levels.clone();
    fixture.configure(move |coordinator| {
        coordinator
            .store
            .record_run(&run("model+sample", "Spec.cfg", 100), &stored)
            .unwrap();
        coordinator
            .store
            .record_run(&run("empty", "Spec.cfg", 200), &[])
            .unwrap();
    });
    for (id, query, expected) in [
        (
            "model+sample",
            "id=unknown&id=model%2Bsample&unused=x",
            levels.as_slice(),
        ),
        ("empty", "id=empty", &[][..]),
    ] {
        let body = assert_client_read_parity(
            &fixture.address,
            &address,
            "GET",
            &format!("{SERIES}?{query}"),
            200,
            b"ignored",
        );
        let generated: wrq_api::types::ClientSeries = serde_json::from_slice(&body).unwrap();
        let old: crate::Response = serde_json::from_slice(&body).unwrap();
        assert_eq!(generated.version, wrq_core::PROTOCOL_VERSION);
        let series = old.series.unwrap();
        assert_eq!(series.run, id);
        assert_eq!(series.series, expected);
    }
    let pairs = format!("?id=empty&{}", "unused=x&".repeat(64));
    let bytes = format!("?id={}", "x".repeat(4097));
    for (query, status, error) in [
        ("?id=missing", 404, Some("no series stored for run missing")),
        ("?id=", 404, Some("no series stored for run ")),
        ("", 400, Some("series requires a run id")),
        (&pairs, 400, None),
        (&bytes, 400, None),
    ] {
        let body = assert_client_read_parity(
            &fixture.address,
            &address,
            "GET",
            &format!("{SERIES}{query}"),
            status,
            b"",
        );
        if let Some(error) = error {
            let refusal: crate::Response = serde_json::from_slice(&body).unwrap();
            assert_eq!(refusal.version, wrq_core::PROTOCOL_VERSION);
            assert_eq!(refusal.code, 64);
            assert_eq!(refusal.error.as_deref(), Some(error));
        }
    }
}

#[test]
fn direct_client_series_preserves_caps_and_methods() {
    use crate::{
        store_tests::{level, run},
        Store as _,
    };

    let (fixture, address) = fixture();
    fixture.configure(|coordinator| {
        let mut point = level(1);
        point.kind = "x".repeat(16 * 1024 * 1024);
        coordinator
            .store
            .record_run(&run("large", "Spec.cfg", 100), &[point])
            .unwrap();
        coordinator
            .store
            .record_run(&run("small", "Spec.cfg", 100), &[level(1)])
            .unwrap();
    });
    let large_path = format!("{SERIES}?id=large");
    assert_client_read_parity(&fixture.address, &address, "GET", &large_path, 413, b"");
    let path = format!("{SERIES}?id=small");
    for (method, status, input) in [
        ("HEAD", 200, &b""[..]),
        ("POST", 405, &b""[..]),
        ("OPTIONS", 405, &b""[..]),
        ("GET", 500, &vec![b'x'; 1_048_577][..]),
    ] {
        assert_client_read_parity(&fixture.address, &address, method, &path, status, input);
    }

    fixture.configure(|coordinator| {
        rusqlite::Connection::open(coordinator.root.join("state.sqlite"))
            .unwrap()
            .execute_batch("DROP TABLE run_series")
            .unwrap();
    });
    let body = assert_client_read_parity(&fixture.address, &address, "GET", &path, 500, b"");
    let refusal: crate::Response = serde_json::from_slice(&body).unwrap();
    assert_eq!(refusal.code, 70);
    assert!(refusal.error.unwrap().contains("no such table: run_series"));
}

#[test]
fn direct_client_series_bounds_waiting_work_without_stalling_other_reads() {
    use crate::{
        store_tests::{level, run},
        Store as _,
    };
    const SERIES_READS: usize = 4;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let levels: Vec<_> = (1..=1000).map(level).collect();
    coordinator
        .store
        .record_run(&run("large", "Spec.cfg", 100), &levels)
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture")
        .unwrap()
        .with_replay(Some(listener))
        .unwrap();
    http.publish_list_snapshot(&mut coordinator);
    http.poll(&mut coordinator).unwrap();
    let asks = http.ask_count();
    let path = format!("{SERIES}?id=large");
    let mut active: Vec<_> = (0..SERIES_READS).map(|_| connect(&address)).collect();
    for socket in &mut active {
        get(socket, &path);
    }
    // Withhold polling so the reads hold admission while waiting on the coordinator.
    wait_for(|| asks.load(Ordering::Relaxed) == SERIES_READS);
    drop(active.pop().unwrap());
    let (status, _, body) = direct_raw(&address, "GET", &path, "");
    assert_eq!(status, 503);
    assert_eq!(body, br#"{"error":"too many HTTP requests"}"#);
    assert_eq!(direct_raw(&address, "GET", CAPABILITIES, "").0, 200);
    assert_eq!(direct_raw(&address, "GET", LS, "").0, 200);
    assert_eq!(asks.load(Ordering::Relaxed), SERIES_READS);

    http.poll(&mut coordinator).unwrap();
    for socket in active {
        let (status, _, body) = reply(&mut BufReader::new(socket));
        assert_eq!(status, 200);
        let old: crate::Response = serde_json::from_slice(&body).unwrap();
        assert_eq!(old.series.unwrap().series, levels);
    }
}

#[test]
fn direct_client_runs_preserves_filters_and_legacy_wire() {
    use crate::{history_query_tests::hashed, Store as _};

    let (fixture, address) = fixture();
    fixture.configure(|coordinator| {
        let mut partial = hashed("partial", 200, "tlc", "old", "c1");
        partial.complete = false;
        partial.outcome = wrq_runner::Outcome::Timeout;
        for entry in [
            hashed("new", 300, "tlx", "spec", "c2"),
            partial,
            hashed("old", 100, "tlx", "spec", "c1"),
            crate::store_tests::run("other", "Other.cfg", 400),
        ] {
            coordinator.store.record_run(&entry, &[]).unwrap();
        }
    });
    for (query, expected) in [
        (RUN_KEY.to_owned(), &["new", "partial", "old"][..]),
        (format!("{RUN_KEY}&outcome=timeout"), &["partial"][..]),
        (format!("{RUN_KEY}&complete=false"), &["partial"][..]),
        (format!("{RUN_KEY}&engine=tlx"), &["new", "old"][..]),
        (format!("{RUN_KEY}&comparable=true"), &["new"][..]),
        (
            format!("{RUN_KEY}&spec_hash=old&comparable=true"),
            &["partial"][..],
        ),
        (
            format!("{RUN_KEY}&config_hash=c1&comparable=false"),
            &["new"][..],
        ),
        (
            format!("{RUN_KEY}&spec_hash=spec&config_hash=c1&comparable=true"),
            &["old"][..],
        ),
        (
            format!("project=missing&{RUN_KEY}&unknown=x"),
            &["new", "partial", "old"][..],
        ),
        ("project=p&job=other&configuration=Spec.cfg".into(), &[][..]),
    ] {
        let bytes = assert_client_read_parity(
            &fixture.address,
            &address,
            "GET",
            &format!("{RUNS}?{query}"),
            200,
            b"",
        );
        let generated: wrq_api::types::ClientRuns = serde_json::from_slice(&bytes).unwrap();
        let old: crate::Response = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(generated.version, wrq_core::PROTOCOL_VERSION);
        let runs = old.runs.unwrap();
        assert_eq!(runs.key.configuration, "Spec.cfg");
        assert_eq!(
            runs.runs
                .iter()
                .map(|run| run.entry.run.as_str())
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn direct_client_runs_preserves_query_validation() {
    let (fixture, address) = fixture();
    let pairs = format!("{RUN_KEY}&{}", "unknown=x&".repeat(64));
    let bytes = format!("{RUN_KEY}&engine={}", "x".repeat(4097));
    for query in [
        "job=model&configuration=Spec.cfg",
        "project=p&configuration=Spec.cfg",
        "project=p&job=model",
        &format!("{RUN_KEY}&complete=1"),
        &format!("{RUN_KEY}&comparable=False"),
        &pairs,
        &bytes,
    ] {
        assert_client_read_parity(
            &fixture.address,
            &address,
            "GET",
            &format!("{RUNS}?{query}"),
            400,
            b"",
        );
    }
}

#[test]
fn direct_client_runs_preserves_caps_and_storage_errors() {
    use crate::Store as _;

    let (fixture, address) = fixture();
    fixture.configure(|coordinator| {
        let mut entry = crate::store_tests::run("large", "Spec.cfg", 100);
        entry.identity = "x".repeat(16 * 1024 * 1024);
        coordinator.store.record_run(&entry, &[]).unwrap();
    });
    let path = format!("{RUNS}?{RUN_KEY}");
    for (method, status, input) in [
        ("GET", 413, &b"ignored"[..]),
        ("HEAD", 200, &b""[..]),
        ("POST", 405, &b""[..]),
        ("GET", 500, &vec![b'x'; 1_048_577][..]),
    ] {
        assert_client_read_parity(&fixture.address, &address, method, &path, status, input);
    }
    fixture.configure(|coordinator| {
        rusqlite::Connection::open(coordinator.root.join("state.sqlite"))
            .unwrap()
            .execute_batch("DROP TABLE run_history")
            .unwrap();
    });
    let fault = assert_client_read_parity(&fixture.address, &address, "GET", &path, 500, b"");
    let fault: crate::Response = serde_json::from_slice(&fault).unwrap();
    assert!(fault.error.unwrap().contains("no such table: run_history"));
}

#[test]
fn direct_client_runs_bounds_waiting_work_without_stalling_other_reads() {
    use crate::Store as _;
    const RUNS_READS: usize = 4;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut entry = crate::store_tests::run("large", "Spec.cfg", 100);
    entry.identity = "x".repeat(300_000);
    coordinator.store.record_run(&entry, &[]).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture")
        .unwrap()
        .with_replay(Some(listener))
        .unwrap();
    http.publish_list_snapshot(&mut coordinator);
    http.poll(&mut coordinator).unwrap();
    let asks = http.ask_count();
    let path = format!("{RUNS}?{RUN_KEY}");
    let mut active: Vec<_> = (0..RUNS_READS).map(|_| connect(&address)).collect();
    for socket in &mut active {
        get(socket, &path);
    }
    // Withhold polling so four real history reads hold admission at the tick.
    wait_for(|| asks.load(Ordering::Relaxed) == RUNS_READS);
    drop(active.pop().unwrap());
    let (status, _, body) = direct_raw(&address, "GET", &path, "");
    assert_eq!(status, 503);
    assert_eq!(body, br#"{"error":"too many HTTP requests"}"#);
    assert_eq!(direct_raw(&address, "GET", CAPABILITIES, "").0, 200);
    assert_eq!(direct_raw(&address, "GET", LS, "").0, 200);
    assert_eq!(asks.load(Ordering::Relaxed), RUNS_READS);

    // The body deadline still applies; the already admitted reads outlast it.
    let mut incomplete = connect(&address);
    incomplete
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(
        incomplete,
        "GET {path} HTTP/1.1\r\nHost: fixture\r\nContent-Length: 5\r\n\r\nx"
    )
    .unwrap();
    assert_closed(&mut incomplete);
    assert_eq!(asks.load(Ordering::Relaxed), RUNS_READS);
    http.poll(&mut coordinator).unwrap();
    for socket in active {
        let (status, _, body) = reply(&mut BufReader::new(socket));
        assert_eq!(status, 200);
        assert!(body.len() > entry.identity.len());
    }
}
