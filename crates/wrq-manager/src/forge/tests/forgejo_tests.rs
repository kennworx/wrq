use crate::forgejo::{
    instance_jobs, new_jobs, one_job_config, poll, read_token, waiting_jobs, Reach,
};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::thread;

fn fake_api(body: &'static str, status: &'static str) -> String {
    fake_api_at("/repos/owner/repo/actions/runners/jobs", body, status)
}

fn fake_api_at(
    path: &'static str,
    body: impl AsRef<str> + Send + 'static,
    status: &'static str,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let body = body.as_ref();
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 2048];
        let count = stream.read(&mut request).unwrap();
        let request = String::from_utf8_lossy(&request[..count]);
        assert!(
            request.starts_with(&format!("GET {path} ")),
            "no labels parameter: Forgejo answers an empty one with no job"
        );
        assert!(request
            .to_ascii_lowercase()
            .contains("authorization: token secret"));
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    format!("http://{address}")
}

fn token() -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(b"secret\n").unwrap();
    file
}

#[test]
fn forgejo_polls_keep_alive_across_token_rotation() {
    crate::forge::poll_http_tests::check_keep_alive(
        "authorization: token ",
        "[]",
        1,
        false,
        |base, token| {
            let base = base.to_owned();
            let token = token.to_owned();
            move || {
                assert!(instance_jobs(&base, &token, &HashSet::new())
                    .unwrap()
                    .is_empty());
            }
        },
    );
}

#[test]
fn forgejo_metadata_requests_keep_alive_across_token_rotation() {
    crate::forge::poll_http_tests::check_keep_alive(
        "authorization: token ",
        r#"{"id":1,"full_name":"a/b"}"#,
        1,
        false,
        |base, token| {
            let base = base.to_owned();
            let token = token.to_owned();
            move || {
                assert_eq!(
                    crate::forgejo::repository_name(&base, 1, &token).unwrap(),
                    "a/b"
                );
            }
        },
    );
}

#[test]
fn forgejo_new_and_duplicate_handles() {
    let response = r#"[{"handle":"h1","runs_on":["cpu-4"],"status":"waiting"},{"handle":"h1","runs_on":[],"status":"waiting"},{"handle":"h2","runs_on":[],"status":"running"}]"#;
    let file = token();
    let jobs = waiting_jobs(
        &fake_api(response, "200 OK"),
        "owner/repo",
        file.path(),
        &HashSet::new(),
    )
    .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].labels, ["cpu-4"]);
    assert_eq!(
        new_jobs(response, &HashSet::from(["h1".to_owned()])).unwrap(),
        []
    );
}

#[test]
fn forgejo_completeness_counts_records_before_deduplication() {
    let record = r#"{"handle":"h1","runs_on":[],"status":"waiting"}"#;
    for (count, expected) in [(49, true), (50, false)] {
        let body = format!("[{}]", vec![record; count].join(","));
        let base = fake_api_at("/admin/actions/runners/jobs", body, "200 OK");
        let (jobs, complete) =
            crate::forgejo::instance_jobs_polled(&base, "secret", &HashSet::new()).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(complete, expected);
    }
}

#[test]
fn forgejo_empty_and_invalid() {
    let file = token();
    for body in ["[]", "null"] {
        assert_eq!(
            waiting_jobs(
                &fake_api(body, "200 OK"),
                "owner/repo",
                file.path(),
                &HashSet::new()
            )
            .unwrap(),
            []
        );
    }
    waiting_jobs(
        &fake_api("bad", "200 OK"),
        "owner/repo",
        file.path(),
        &HashSet::new(),
    )
    .unwrap_err();
    waiting_jobs(
        &fake_api("{}", "500 Internal Server Error"),
        "owner/repo",
        file.path(),
        &HashSet::new(),
    )
    .unwrap_err();
}

#[test]
fn forgejo_waiting_job_keeps_workflow_name_and_run_id() {
    let jobs = new_jobs(
        r#"[{"handle":"h1","runs_on":[],"status":"waiting","repo_id":42,"run_id":3106,"name":"gate"}]"#,
        &HashSet::new(),
    ).unwrap();
    assert_eq!((jobs[0].run_id, jobs[0].name.as_str()), (3106, "gate"));
}

#[test]
fn forgejo_instance_route_returns_jobs_with_their_repository_id() {
    let response = r#"[{"handle":"h1","runs_on":["cpu-4"],"status":"waiting","repo_id":42},{"handle":"h2","runs_on":[],"status":"running","repo_id":43}]"#;
    let file = token();
    let jobs = instance_jobs(
        &fake_api_at("/admin/actions/runners/jobs", response, "200 OK"),
        file.path(),
        &HashSet::new(),
    )
    .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!((jobs[0].handle.as_str(), jobs[0].repo_id), ("h1", 42));
    instance_jobs(
        &fake_api_at("/admin/actions/runners/jobs", "{}", "403 Forbidden"),
        file.path(),
        &HashSet::new(),
    )
    .unwrap_err();
}

#[test]
fn forgejo_repository_lookup_uses_id_endpoint() {
    let file = token();
    let base = fake_api_at(
        "/repositories/42",
        r#"{"id":42,"full_name":"team/demo"}"#,
        "200 OK",
    );
    assert_eq!(
        crate::forgejo::repository_name(&base, 42, file.path()).unwrap(),
        "team/demo"
    );
}

#[test]
fn forgejo_token_permissions() {
    let file = token();
    assert_eq!(read_token(file.path()).unwrap(), "secret");
    std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
    read_token(file.path()).unwrap_err();
}

#[test]
fn forgejo_world_readable_secret_error_hides_value() {
    let file = token();
    std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
    let error = read_token(file.path()).unwrap_err().to_string();
    assert!(error.contains("mode 600"));
    assert!(!error.contains("secret"));
}

#[test]
fn forgejo_empty_token_is_refused() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(b"  \n").unwrap();
    read_token(file.path()).unwrap_err();
}

#[test]
fn forgejo_poll_uses_configured_repositories() {
    let file = token();
    let mut config = wrq_core::HostConfig::parse(&format!(
        "[cpus]\ngeneral = [0]\ntla = [1]\n[memory]\ntotal = \"2GiB\"\nreserve = \"1GiB\"\n\
         [forges.forgejo]\nkind = 'forgejo'\napi_url = \"http://unused\"\nrepositories = []\ntoken_file = {:?}\n",
        file.path().to_string_lossy()
    ))
    .unwrap()
    .only_forgejo().unwrap().clone();
    assert_eq!(poll("http://unused", &config, &HashSet::new()).unwrap(), []);
    config.repositories.push("owner/repo".into());
    let base = fake_api(
        r#"[{"handle":"h1","runs_on":[],"status":"waiting"}]"#,
        "200 OK",
    );
    assert_eq!(poll(&base, &config, &HashSet::new()).unwrap().len(), 1);
    config.repositories = vec!["invalid".into()];
    poll("http://unused", &config, &HashSet::new()).unwrap_err();
}

#[test]
fn forgejo_poll_takes_only_jobs_with_the_job_label() {
    let file = token();
    let mut config = wrq_core::HostConfig::parse(&format!(
        "[cpus]\ngeneral = [0]\ntla = [1]\n[memory]\ntotal = \"2GiB\"\nreserve = \"1GiB\"\n\
         [forges.forgejo]\nkind = 'forgejo'\napi_url = \"http://unused\"\nrepositories = [\"owner/repo\"]\ntoken_file = {:?}\n\
         job_label = \"wrq-ci\"\n",
        file.path().to_string_lossy()
    ))
    .unwrap()
    .only_forgejo().unwrap().clone();
    let response = r#"[{"handle":"old","runs_on":["ubuntu-latest"],"status":"waiting"},{"handle":"none","runs_on":[],"status":"waiting"},{"handle":"new","runs_on":["wrq-ci","cpu-4"],"status":"waiting"}]"#;
    let jobs = poll(&fake_api(response, "200 OK"), &config, &HashSet::new()).unwrap();
    assert_eq!(
        jobs.iter()
            .map(|job| job.handle.as_str())
            .collect::<Vec<_>>(),
        ["new"]
    );
    config.job_label = None;
    assert_eq!(
        poll(&fake_api(response, "200 OK"), &config, &HashSet::new())
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn tools_option_uses_admitted_cap_and_deduplicates_allowlist() {
    let reach = Reach {
        tools_max_bytes: Some(10 * 1024 * 1024 * 1024),
        valid_volumes: vec!["wrq-tools".into()],
        ..Reach::default()
    };
    let text = one_job_config("0", "1g", 60, "net", ("j", "r", "h"), None, &reach, false).unwrap();
    let value: serde_norway::Value = serde_norway::from_str(&text).unwrap();
    assert!(value["container"]["options"]
        .as_str()
        .unwrap()
        .contains("-v wrq-tools:/opt/wrq/tools -e WRQ_TOOLS_MAX_BYTES=10737418240"));
    assert_eq!(
        value["container"]["valid_volumes"]
            .as_sequence()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn test_one_job_config_resource_shapes() {
    let default: serde_norway::Value = serde_norway::from_str(include_str!(
        "../../../tests/fixtures/forgejo-runner-v13.2.0.yaml"
    ))
    .unwrap();
    for (cpus, memory, timeout) in [
        ("0,1,2,3", "8g", 10800),
        ("4,6,8,10,12,14,16,18", "45g", 90),
    ] {
        let generated: serde_norway::Value = serde_norway::from_str(
            &one_job_config(
                cpus,
                memory,
                timeout,
                "wrq-test-default",
                ("ci-j", "r1", "host"),
                None,
                &Reach::default(),
                false,
            )
            .unwrap(),
        )
        .unwrap();
        let mut expected = default.clone();
        expected["runner"]["timeout"] = serde_norway::Value::String(format!("{timeout}s"));
        expected["container"]["options"] = serde_norway::Value::String(format!(
            "--cpuset-cpus {cpus} --memory {memory} --label wrq.managed=true \
                 --label wrq.component=ci-task --label wrq.job=ci-j --label wrq.runner=r1 --label wrq.host=host -v wrq-tools:/opt/wrq/tools -e WRQ_TOOLS_MAX_BYTES=42949672960"
        ));
        expected["container"]["network"] = serde_norway::Value::String("wrq-test-default".into());
        expected["container"]["valid_volumes"] = serde_norway::to_value(vec!["wrq-tools"]).unwrap();
        assert_eq!(generated, expected);
    }
}
