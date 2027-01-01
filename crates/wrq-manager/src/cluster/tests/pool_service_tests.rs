include!("pool_service_tests/start_confirmation.rs");
include!("pool_service_tests/tools_and_admission.rs");
include!("pool_service_tests/reopen_and_socket.rs");
include!("pool_service_tests/retention.rs");
include!("pool_service_tests/image_preparation.rs");
include!("pool_service_tests/image_retry.rs");
include!("pool_service_tests/lent_recovery.rs");
include!("pool_service_tests/placement_and_coverage.rs");
include!("pool_service_tests/reclaim.rs");
include!("pool_service_tests/load.rs");
include!("pool_service_tests/telemetry.rs");
#[path = "pool_service_tests/inventory.rs"]
mod inventory;
