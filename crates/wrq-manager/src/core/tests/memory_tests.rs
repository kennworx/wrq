//! The production cap on ended jobs.
#![cfg(target_os = "linux")]

#[test]
fn ended_cap_defaults_to_production_value() {
    assert_eq!(crate::model::ended_kept(), 500);
}
