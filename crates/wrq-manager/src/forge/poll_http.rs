//! Named polls can overlap at one origin. Let them reuse their connections up to
//! the shared limit for each timeout and redirect policy. ureq is built without
//! cookies; authentication headers belong to requests, never to the pool.

pub(super) fn agent_builder() -> ureq::AgentBuilder {
    const MAX_IDLE: usize = 16;
    crate::http_tls::agent_builder()
        .max_idle_connections(MAX_IDLE)
        .max_idle_connections_per_host(MAX_IDLE)
}
