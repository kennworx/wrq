/// The route a fake Forgejo serves: one repository's, or the instance's admin route.
pub(crate) const REPOSITORY_ROUTE: &str = "/repos/owner/repo/actions/runners/jobs";
pub(crate) const INSTANCE_ROUTE: &str = "/admin/actions/runners/jobs";

/// A fake Forgejo that answers every request to its route with the current list of waiting
/// handles (all of repository 42), or the status in `fail`, and counts the requests it served.
pub(crate) struct FakeForgejo {
    pub(crate) url: String,
    pub(crate) handles: Arc<Mutex<Vec<String>>>,
    pub(crate) fail: Arc<Mutex<Option<u16>>>,
    pub(crate) requests: Arc<AtomicUsize>,
    repository: Arc<Mutex<Option<&'static str>>>,
    repository_requests: Arc<AtomicUsize>,
    pub(crate) task_requests: Arc<AtomicUsize>,
    pub(crate) task_body: Arc<Mutex<String>>,
    pub(crate) hold_tasks: Arc<std::sync::atomic::AtomicBool>,
    writes: Arc<AtomicUsize>,
}

impl FakeForgejo {
    pub(crate) fn start(handles: &[&str]) -> Self {
        Self::start_at(REPOSITORY_ROUTE, handles)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "keep the fixture's HTTP routes and their request counters together"
    )]
    pub(crate) fn start_at(route: &'static str, handles: &[&str]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let fake = Self {
            url,
            handles: Arc::new(Mutex::new(
                handles.iter().map(|h| (*h).to_owned()).collect(),
            )),
            fail: Arc::default(),
            requests: Arc::default(),
            repository: Arc::default(),
            repository_requests: Arc::default(),
            task_requests: Arc::default(),
            task_body: Arc::new(Mutex::new(
                r#"{"workflow_runs":[{"id":7,"status":"failure"}],"total_count":1}"#.into(),
            )),
            hold_tasks: Arc::default(),
            writes: Arc::default(),
        };
        let writes = Arc::clone(&fake.writes);
        let repository = Arc::clone(&fake.repository);
        let repository_requests = Arc::clone(&fake.repository_requests);
        let (task_requests, task_body, hold_tasks) = (
            fake.task_requests.clone(),
            fake.task_body.clone(),
            fake.hold_tasks.clone(),
        );
        let (list, fail, count) = (
            Arc::clone(&fake.handles),
            Arc::clone(&fake.fail),
            Arc::clone(&fake.requests),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = [0; 4096];
                let read = stream.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..read]).to_lowercase();
                if !request.starts_with("get ") {
                    writes.fetch_add(1, Ordering::SeqCst);
                }
                if request.starts_with("get /repos/owner/repo/actions/tasks") {
                    assert!(request.contains("authorization: token secret"));
                    task_requests.fetch_add(1, Ordering::SeqCst);
                    let start = Instant::now();
                    while hold_tasks.load(Ordering::SeqCst)
                        && start.elapsed() < Duration::from_millis(900)
                    {
                        wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
                    }
                    let body = task_body.lock().unwrap();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    continue;
                }
                if request.starts_with("get /repositories/") {
                    repository_requests.fetch_add(1, Ordering::SeqCst);
                    let (status, body) = repository.lock().unwrap().map_or_else(
                        || ("404 Not Found", String::new()),
                        |name| {
                            (
                                "200 OK",
                                serde_json::json!({"id":42,"full_name":name}).to_string(),
                            )
                        },
                    );
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                    continue;
                }
                if request.contains("/actions/runs/77 ") {
                    let body = r#"{"id":77,"repository":{"id":42},"index_in_repo":1,"workflow_id":"checks.yml","html_url":"http://unused","commit_sha":"01234567"}"#;
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                    continue;
                }
                assert!(
                    request.starts_with(&format!("get {route} ")),
                    "no labels parameter: Forgejo answers an empty one with no job"
                );
                assert!(request.contains("authorization: token secret"));
                count.fetch_add(1, Ordering::SeqCst);
                let failing = *fail.lock().unwrap();
                let (status, body) = if let Some(code) = failing {
                    (format!("{code} Error"), String::new())
                } else {
                    let run_id = if repository.lock().unwrap().is_some() {
                        77
                    } else {
                        0
                    };
                    let records: Vec<_> = list
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|h| serde_json::json!({"handle": h, "runs_on": runs_on(h), "status": "waiting", "repo_id": 42, "run_id": run_id, "name": if h == "instance-handle" { "gate" } else { "" }}))
                        .collect();
                    ("200 OK".into(), serde_json::to_string(&records).unwrap())
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        fake
    }
}

/// A handle that starts with `wrq-` asks for the `wrq-ci` label, any other for none.
fn runs_on(handle: &str) -> Vec<&'static str> {
    if handle.starts_with("wrq-") {
        vec!["wrq-ci"]
    } else {
        vec![]
    }
}
