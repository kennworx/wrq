// r[verify jobs.tools-cap]
#[test]
fn tools_cap_reaches_override_from_admission() {
    use std::path::Path;
    use wrq_core::{
        Compose, HostConfig, JobFile, JobId, JobKind, JobRequest, Ledger, OverrideRequest,
    };
    let config = HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[tools]\nmax_size='10GiB'\n").unwrap();
    let mut ledger = Ledger::new(config);
    ledger
        .submit(JobRequest {
            id: JobId::new("j"),
            kind: JobKind::Container,
            priority: None,
            cpus: Some(1),
            memory_mib: Some(1024),
            size: None,
        })
        .unwrap();
    let admission = ledger.admit_all().pop().unwrap();
    let jobs = JobFile::parse("[jobs.j]\nkind='container'\ncpus=1\nmemory='1GiB'\ntimeout='1m'\ncompose='c.yml'\nservice='job'\ntools=true\n").unwrap();
    let job = crate::service::admitted_container_job(jobs.job("j").unwrap(), &admission);
    let compose = Compose::load(Path::new("/tree"), Path::new("c.yml"), &|_| {
        Ok("services:\n  job:\n    image: alpine\n".into())
    })
    .unwrap();
    let yaml = wrq_core::compose_override(&OverrideRequest {
        job: &job,
        compose: &compose,
        job_id: "j",
        project_name: "p",
        host: "h",
        cpu_ids: &admission.cpus,
        tests_pool: admission.tests_pool.as_ref(),
        args: &[],
    })
    .unwrap()
    .to_yaml()
    .unwrap();
    assert!(
        yaml.contains("WRQ_TOOLS_MAX_BYTES: '10737418240'"),
        "{yaml}"
    );
}

#[test]
fn slow_verb_diagnostic_names_verb_job_and_milliseconds() {
    let message =
        crate::service::slow_verb("wait", Some("job-1"), Duration::from_millis(2123)).unwrap();
    assert!(message.contains("wait"));
    assert!(message.contains("job-1"));
    assert!(message.contains("2123"));
    assert!(crate::service::slow_verb("wait", None, Duration::from_secs(2)).is_none());
    let mut log = Vec::new();
    let result = crate::service::timed_verb("wait", Some("job-1"), &mut log, || {
        wrq_runner::clock::sleep_blocking(Duration::from_millis(2100));
        42
    });
    assert_eq!(result, 42);
    let logged = String::from_utf8(log).unwrap();
    let millis = logged
        .split("elapsed_ms=")
        .nth(1)
        .unwrap()
        .trim()
        .parse::<u64>()
        .unwrap();
    assert!(logged.contains("verb=wait job=job-1"), "{logged}");
    assert!(millis >= 2100, "{logged}");
}

#[test]
fn slow_pass_names_each_http_and_socket_request() {
    let stages = [
        ("reload_and_http", Duration::from_millis(100)),
        ("request", Duration::from_millis(200)),
        ("observe", Duration::from_secs(6)),
    ];
    let requests = "requests=[http path=/api/v1/jobs/old client=127.0.0.1:5000 elapsed_ms=100; socket verb=ls elapsed_ms=200]";
    let line =
        crate::service::slow_pass(Duration::from_millis(6300), &stages, Some(requests)).unwrap();
    assert!(line.contains(requests), "{line}");
    let without = crate::service::slow_pass(Duration::from_millis(6300), &stages, None).unwrap();
    assert_eq!(without, "wrq: slow observe loop elapsed_ms=6300 waited_on=reload_and_http=100ms,request=200ms,observe=6000ms");
    let mut timing = crate::service::PassTiming::new();
    timing.add_requests(vec![
        "http path=\"/api/v1/jobs/old\" client=127.0.0.1:5000 elapsed_ms=100".into(),
    ]);
    timing.mark_request(Some("verb=ls".into()));
    let actual = timing.line(Duration::from_secs(6)).unwrap();
    assert!(
        actual.contains("http path=\"/api/v1/jobs/old\" client=127.0.0.1:5000 elapsed_ms=100"),
        "{actual}"
    );
    assert!(actual.contains("socket verb=ls elapsed_ms="), "{actual}");
}

#[test]
fn slow_observe_pass_records_its_stages() {
    let stages = [
        ("observe", Duration::from_millis(5312)),
        ("request", Duration::from_millis(9)),
    ];
    let line =
        crate::service::slow_pass(Duration::from_millis(6000), &stages, Some("verb=ls")).unwrap();
    assert!(line.contains("verb=ls"), "{line}");
    assert!(line.contains("elapsed_ms=6000"), "{line}");
    assert!(line.contains("observe=5312ms"), "{line}");
    assert!(line.contains("request=9ms"), "{line}");
    let slow = [("request", Duration::from_millis(2001))];
    let line = crate::service::slow_pass(Duration::from_millis(6000), &slow, Some("verb=ls job=j"))
        .unwrap();
    assert!(line.contains("verb=ls job=j"), "{line}");
    let boundary = [("request", Duration::from_secs(2))];
    assert!(
        crate::service::slow_pass(Duration::from_secs(6), &boundary, Some("verb=ls"))
            .unwrap()
            .contains("verb=ls")
    );
    assert!(crate::service::slow_pass(Duration::from_secs(5), &stages, None).is_none());
    let mut timing = crate::service::PassTiming::with_started(
        Instant::now().checked_sub(Duration::from_secs(6)).unwrap(),
    );
    timing.mark("observe");
    drop(timing);
}

#[test]
fn socket_response_returns_verb_and_optional_job_for_diagnostics() {
    use std::os::unix::net::UnixStream;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::progress_tests::coordinator(&dir);
    for id in [None, Some("job-1")] {
        let (_client, server) = UnixStream::pair().unwrap();
        let mut request = Request::new("status");
        request.id = id.map(str::to_owned);
        let detail = crate::service::respond_parsed(
            &mut coordinator,
            &|_, _| anyhow::bail!("unexpected log request"),
            server,
            &request,
            &|_| {},
        );
        assert_eq!(
            detail,
            if id.is_some() {
                "verb=status job=job-1"
            } else {
                "verb=status"
            }
        );
    }
}
