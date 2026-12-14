//! Generated HTTP, runner and draft peer contracts for wrq.

/// Draft mgr-to-mgr wire types, client and irpc protocol (ALPN `wrq/peer/1`).
#[allow(
    missing_docs,
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::indexing_slicing,
    clippy::unused_result_ok,
    reason = "generated"
)]
#[path = "generated/peer"]
pub mod peer {
    pub mod client;
    pub mod irpc;
    pub mod types;
}

/// Coordinator-to-runner wire types, client and irpc protocol.
#[allow(
    missing_docs,
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::indexing_slicing,
    clippy::unused_result_ok,
    reason = "generated"
)]
#[path = "generated/runner"]
pub mod runner {
    pub mod client;
    pub mod irpc;
    pub mod types;
}

/// Server traits and routes.
#[allow(
    missing_docs,
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::map_err_ignore,
    clippy::indexing_slicing,
    reason = "generated"
)]
#[path = "generated/api/axum.rs"]
pub mod api;
/// Typed HTTP client.
#[allow(
    missing_docs,
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::map_err_ignore,
    clippy::indexing_slicing,
    reason = "generated"
)]
#[path = "generated/api/client.rs"]
pub mod client;
/// Wire types.
#[allow(
    missing_docs,
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::map_err_ignore,
    clippy::indexing_slicing,
    reason = "generated"
)]
#[path = "generated/api/types.rs"]
pub mod types;
