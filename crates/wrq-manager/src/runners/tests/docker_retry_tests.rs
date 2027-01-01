use super::*;

#[test]
fn docker_retry_backs_off_resets_and_reports_the_last_failure_at_the_limit() {
    let mut retry = DockerRetry::default();
    let start = Instant::now();
    let fail =
        || Err(wrq_runner::Error::Docker("docker image ls: still running after 30s".into()).into());
    assert!(retry.due(start));
    assert!(!retry.finish("maintenance", fail(), start).unwrap());
    assert!(!retry.due(start));
    assert_eq!(
        retry.delay(start + Duration::from_millis(980)),
        Duration::from_millis(20)
    );
    assert!(retry.due(start + Duration::from_secs(1)));
    assert!(!retry
        .finish("maintenance", fail(), start + Duration::from_secs(1))
        .unwrap());
    assert!(!retry.due(start + Duration::from_secs(2)));
    assert!(retry
        .finish("maintenance", Ok(()), start + Duration::from_secs(3))
        .unwrap());
    let again = start + Duration::from_mins(15);
    assert!(!retry.finish("maintenance", fail(), again).unwrap());
    let last =
        Err(wrq_runner::Error::Docker("docker image ls: database inaccessible".into()).into());
    let error = retry
        .finish("maintenance", last, again + Duration::from_mins(10))
        .unwrap_err();
    assert_eq!(format!("{error:#}"), "maintenance: Docker still failing after 10 minutes (2 failures): docker image ls: database inaccessible");
    let error = retry
        .finish("maintenance", Err(anyhow::anyhow!("disk full")), again)
        .unwrap_err();
    assert_eq!(error.to_string(), "disk full");
}
