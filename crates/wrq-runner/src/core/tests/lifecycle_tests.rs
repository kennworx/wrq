use crate::{
    docker::{Container, ContainerConfig, ContainerState},
    lifecycle::decide,
    retention_tests::attempt,
    Outcome, Pause, PauseKind,
};

include!("lifecycle_tests/cap_stopping.rs");
include!("lifecycle_tests/settlement_records.rs");
include!("lifecycle_tests/container_outcomes.rs");
include!("lifecycle_tests/model_outcomes.rs");
