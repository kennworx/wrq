use crate::{
    docker::{Docker, ImageInfo, ImageRemoval},
    retention::{orphan, owned},
    runner::Result,
    Error, Runner, RunnerConfig,
};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
};

include!("retention_tests/policy_and_fixture.rs");
include!("retention_tests/volume_identity.rs");
include!("retention_tests/orphan_identity.rs");
include!("retention_tests/owned_cleanup.rs");
include!("retention_tests/state_and_coverage.rs");
