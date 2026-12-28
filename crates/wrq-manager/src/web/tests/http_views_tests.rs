use crate::http_tests::Fixture;
use serde_json::{json, Value};

#[path = "http_views_legacy_types_tests.rs"]
pub(crate) mod legacy;

// Keep the shared fixtures and test names in this module.
include!("http_views_tests/job_records.rs");
include!("http_views_tests/step_records.rs");
include!("http_views_tests/waiting_records.rs");
include!("http_views_tests/host_records.rs");
include!("http_views_tests/model_records.rs");
include!("http_views_tests/admission_records.rs");
include!("http_views_tests/pool_records.rs");
