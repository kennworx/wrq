//! Real-Docker tests run only through the guarded and labelled e2e entry point.
pub fn allowed() -> bool {
    let context = std::env::var("WRQ_TEST_DOCKER_CONTEXT").unwrap_or_default();
    let allowed = !context.is_empty()
        && std::env::var("WRQ_E2E_DOCKER_READY").as_deref() == Ok("1")
        && std::env::var("DOCKER_CONTEXT").as_deref() == Ok(context.as_str());
    if !allowed {
        assert!(
            std::env::var_os("WRQ_E2E_ARCHIVE").is_none(),
            "scheduled proof lost its disposable engine context"
        );
        eprintln!(
            "skip: use just e2e with WRQ_TEST_DOCKER_CONTEXT naming a disposable Docker context"
        );
    }
    allowed
}
