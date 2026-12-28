pub(crate) mod autoupdate;
pub(crate) mod fleet_restart;
pub(crate) mod github_release;
#[cfg(test)]
#[path = "tests/github_release_tests.rs"]
pub(crate) mod github_release_tests;
pub(crate) mod handover;
pub(crate) mod switch;
pub(crate) mod switch_check;
#[cfg(test)]
#[path = "tests/switch_check_tests.rs"]
pub(crate) mod switch_check_tests;
pub(crate) mod switch_guard;
#[cfg(test)]
#[path = "tests/switch_guard_tests.rs"]
pub(crate) mod switch_guard_tests;
#[cfg(test)]
#[path = "tests/switch_tests.rs"]
pub(crate) mod switch_tests;
pub(crate) mod update;
pub(crate) mod update_apply;
pub(crate) mod update_check;
pub(crate) mod update_startup;
pub(crate) mod update_status;
pub(crate) mod version_build;
pub(crate) mod version_build_service;
#[cfg(test)]
#[path = "tests/version_build_tests.rs"]
pub(crate) mod version_build_tests;
pub(crate) mod version_history;
#[cfg(test)]
#[path = "tests/version_history_tests.rs"]
pub(crate) mod version_history_tests;
pub(crate) mod version_inventory;
