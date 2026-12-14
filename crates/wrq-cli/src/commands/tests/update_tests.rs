use super::*;

#[test]
fn update_interrupt_does_not_cancel_the_build() {
    let error = check_interrupt(&AtomicBool::new(true)).unwrap_err();
    assert_eq!(
        error.downcast_ref::<RemoteFault>().map(|fault| fault.code),
        Some(130)
    );
    assert!(error.to_string().contains("build was not cancelled"));
}

#[test]
fn update_reports_an_invalid_http_request_as_usage() {
    let error = call_error(Error::<()>::Request("invalid URL".into()), true, false);
    assert_eq!(error.to_string(), "invalid URL");
    assert!(!error.is::<RemoteFault>());
}
