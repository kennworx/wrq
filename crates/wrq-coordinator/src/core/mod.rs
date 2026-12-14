pub(crate) mod admission_cpu;
#[cfg(test)]
#[path = "tests/admission_cpu_tests.rs"]
pub(crate) mod admission_cpu_tests;
pub(crate) mod admission_memory;
#[cfg(test)]
#[path = "tests/admission_memory_tests.rs"]
pub(crate) mod admission_memory_tests;
pub(crate) mod client_waiting;
#[cfg(test)]
#[path = "tests/client_waiting_tests.rs"]
pub(crate) mod client_waiting_tests;
pub(crate) mod controls;
#[cfg(test)]
#[path = "tests/controls_tests.rs"]
pub(crate) mod controls_tests;
pub(crate) mod coordinator;
#[cfg(test)]
#[path = "tests/coordinator_tests.rs"]
pub(crate) mod coordinator_tests;
pub mod cpu_discovery;
#[cfg(test)]
#[path = "tests/cpu_discovery_tests.rs"]
pub(crate) mod cpu_discovery_tests;
#[cfg(test)]
#[path = "tests/cpu_host_tests.rs"]
pub(crate) mod cpu_host_tests;
#[cfg(test)]
#[path = "tests/docker_fixture_tests.rs"]
pub(crate) mod docker_fixture_tests;
pub(crate) mod fallback_pins;
#[cfg(test)]
#[path = "tests/fixture_tests.rs"]
pub(crate) mod fixture_tests;
#[cfg(any(test, feature = "fixtures"))]
pub mod fixtures;
#[cfg(test)]
#[path = "tests/input_retention_tests.rs"]
pub(crate) mod input_retention_tests;
pub(crate) mod jobs;
#[cfg(test)]
#[path = "tests/jobs_tests.rs"]
pub(crate) mod jobs_tests;
#[cfg(test)]
#[path = "tests/latency_tests.rs"]
pub(crate) mod latency_tests;
#[cfg(test)]
#[path = "tests/local_admission_tests.rs"]
pub(crate) mod local_admission_tests;
#[cfg(test)]
#[path = "tests/memory_tests.rs"]
pub(crate) mod memory_tests;
pub(crate) mod model;
pub(crate) mod original_selection;
pub(crate) mod overload_freeze;
#[cfg(test)]
#[path = "tests/overload_freeze_tests.rs"]
pub(crate) mod overload_freeze_tests;
#[cfg(test)]
#[path = "tests/poll_load_tests.rs"]
pub(crate) mod poll_load_tests;
#[cfg(test)]
#[path = "tests/privileged_tests.rs"]
pub(crate) mod privileged_tests;
pub(crate) mod reload;
#[cfg(test)]
#[path = "tests/reload_tests.rs"]
pub(crate) mod reload_tests;
pub(crate) mod resume;
#[cfg(test)]
#[path = "tests/resume_tests.rs"]
pub(crate) mod resume_tests;
#[cfg(test)]
#[path = "tests/save_metrics_tests.rs"]
pub(crate) mod save_metrics_tests;
pub(crate) mod service;
#[cfg(test)]
#[path = "tests/service_tests.rs"]
pub(crate) mod service_tests;
pub(crate) mod start_confirmation;
pub(crate) mod startup;
pub(crate) mod submit;
#[cfg(test)]
#[path = "tests/submit_tests.rs"]
pub(crate) mod submit_tests;
#[cfg(test)]
#[path = "tests/tla_series_docker_tests.rs"]
pub(crate) mod tla_series_docker_tests;
#[cfg(test)]
#[path = "tests/tla_service_tests.rs"]
pub(crate) mod tla_service_tests;
