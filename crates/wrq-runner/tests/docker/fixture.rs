/// `Runner::poll` makes Docker calls that a busy daemon answers late or not at all; such a call is
/// retried up to the wait's ceiling, any other fault fails the test at once. (Its usage is read from
/// cgroup files, so it asks for no `docker stats`; the wait still matches that call's fault text.)
fn poll_patiently(runner: &Runner, id: &str) -> wrq_runner::Attempt {
    wait::patiently(&format!("a docker stats reply while polling {id}"), || {
        wait::busy_host(runner.poll(id))
    })
}

/// `Runner::cancel` polls first, so it meets the same busy-host fault as [`poll_patiently`].
fn cancel_patiently(runner: &Runner, id: &str) -> wrq_runner::Attempt {
    wait::patiently(
        &format!("a docker stats reply while cancelling {id}"),
        || wait::busy_host(runner.cancel(id)),
    )
}

fn fixture(script: &str) -> (scratch::Scratch, Runner, wrq_core::ContainerJob) {
    let dir = scratch::Scratch::new();
    fs::create_dir(dir.path().join("tree")).unwrap();
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    working_dir: /work\n",
    )
    .unwrap();
    let text = format!(
        "[jobs.test]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='32m'\ntimeout='300s'\ncommand=['sh','-c',{}]\n",
        serde_json::to_string(script).unwrap()
    );
    let job = JobFile::parse(&text).unwrap().job("test").unwrap().clone();
    let config = RunnerConfig {
        host: format!("test-{}", dir.path().file_name().unwrap().to_string_lossy()),
        stop_grace: Duration::from_secs(1),
        state_copy_retry_delays: [Duration::ZERO; 2],
        ..RunnerConfig::default()
    };
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
    (dir, runner, job)
}
