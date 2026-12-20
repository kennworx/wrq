pub(crate) mod cloud_provider;
pub(crate) mod deploy_hold;
pub(crate) mod drain;
#[cfg(test)]
#[path = "tests/drain_tests.rs"]
pub(crate) mod drain_tests;
pub(crate) mod drain_view;
#[cfg(test)]
#[path = "tests/drain_view_tests.rs"]
pub(crate) mod drain_view_tests;
#[cfg(test)]
#[path = "tests/e2e_gce_provider.rs"]
mod e2e_gce_provider;
pub(crate) mod elastic_dry_run;
#[cfg(test)]
#[path = "tests/elastic_dry_run_tests.rs"]
pub(crate) mod elastic_dry_run_tests;
pub(crate) mod elastic_reconciler;
#[cfg(test)]
#[path = "tests/elastic_reconciler_tests.rs"]
pub(crate) mod elastic_reconciler_tests;
pub(crate) mod enrollment;
#[cfg(test)]
#[path = "tests/enrollment_tests.rs"]
pub(crate) mod enrollment_tests;
pub(crate) mod gce_provider;
#[cfg(test)]
#[path = "tests/gce_provider_tests.rs"]
pub(crate) mod gce_provider_tests;
pub(crate) mod lend_reclaim;
#[cfg(test)]
#[path = "tests/lend_reclaim_tests.rs"]
pub(crate) mod lend_reclaim_tests;
pub(crate) mod mgr_key;
pub(crate) mod openbao;
#[cfg(test)]
#[path = "tests/openbao_tests.rs"]
pub(crate) mod openbao_tests;
pub(crate) mod peer_blob;
#[cfg(test)]
#[path = "tests/peer_blob_tests.rs"]
pub(crate) mod peer_blob_tests;
pub(crate) mod peer_executor;
#[cfg(test)]
#[path = "tests/peer_executor_tests.rs"]
pub(crate) mod peer_executor_tests;
pub(crate) mod peer_link;
#[cfg(test)]
#[path = "tests/peer_link_tests.rs"]
pub(crate) mod peer_link_tests;
#[cfg(test)]
#[path = "tests/peer_model_check_tests.rs"]
pub(crate) mod peer_model_check_tests;
pub(crate) mod peer_owner;
#[cfg(test)]
#[path = "tests/peer_owner_tests.rs"]
pub(crate) mod peer_owner_tests;
pub(crate) mod peer_queue_sync;
#[cfg(test)]
#[path = "tests/peer_queue_sync_tests.rs"]
pub(crate) mod peer_queue_sync_tests;
pub(crate) mod peer_restricted;
#[cfg(test)]
#[path = "tests/peer_restricted_tests.rs"]
pub(crate) mod peer_restricted_tests;
pub(crate) mod peer_runtime;
#[cfg(test)]
#[path = "tests/peer_runtime_tests.rs"]
pub(crate) mod peer_runtime_tests;
pub(crate) mod planner_bridge;
#[cfg(test)]
#[path = "tests/planner_bridge_tests.rs"]
pub(crate) mod planner_bridge_tests;
pub(crate) mod pool_config;
#[cfg(test)]
#[path = "tests/pool_config_tests.rs"]
pub(crate) mod pool_config_tests;
pub(crate) mod pool_contact;
#[cfg(test)]
#[path = "tests/pool_contact_tests.rs"]
pub(crate) mod pool_contact_tests;
pub(crate) mod pool_growth;
pub(crate) mod pool_image_fence;
pub(crate) mod pool_placement_lease;
pub(crate) mod pool_reclaim;
pub(crate) mod pool_service;
#[cfg(test)]
#[path = "tests/pool_service_tests.rs"]
pub(crate) mod pool_service_tests;
pub(crate) mod replacement;
