#[test]
fn real_docker_guard_refuses_without_disposable_context() {
    std::env::remove_var("WRQ_TEST_DOCKER_CONTEXT");
    std::env::remove_var("WRQ_E2E_DOCKER_READY");
    std::env::remove_var("WRQ_URL");
    std::env::remove_var("WRQ_CONTEXT");
    let config = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    assert!(!e2e_guard::allowed());
    let _fake = wrq_runner::MockEngine::install();
    e2e_dogfood::docker_dogfood_clippy_job_reports_the_clippy_result();
    e2e_ruex_shaped::docker_ruex_shaped_database_job_output_limits_and_cleanup();
    e2e_ruex_shaped::docker_ruex_shaped_privileged_refusals_and_accepted_job();
}

#[test]
fn real_docker_cli_entry_points_require_the_e2e_guard() {
    for (source, name) in [
        (
            include_str!("../support/dogfood_e2e.rs"),
            "docker_dogfood_clippy_job_reports_the_clippy_result",
        ),
        (
            include_str!("../support/ruex_shaped_e2e.rs"),
            "docker_ruex_shaped_database_job_output_limits_and_cleanup",
        ),
        (
            include_str!("../support/ruex_shaped_e2e.rs"),
            "docker_ruex_shaped_privileged_refusals_and_accepted_job",
        ),
    ] {
        assert!(
            source.contains(&format!(
                "fn {name}() {{\n    if !super::e2e_guard::allowed()"
            )),
            "{name} must refuse before creating a fixture"
        );
    }
}
