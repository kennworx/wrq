//! The tests pool on a real Docker, in the `e2e` set: see [`e2e`].

#[path = "support/docker_tests_pool_e2e.rs"]
mod e2e;
#[path = "support/scratch.rs"]
mod scratch;
#[path = "support/wait.rs"]
mod wait;
