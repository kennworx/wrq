//! In-process mock [`ContainerEngine`] for unit and integration tests.
//!
//! Replaces external fake `docker` binaries by implementing container, image,
//! volume, network, compose, build, and archive operations directly in memory
//! (and a private `TempDir` for container filesystems and cgroups) with zero
//! `PATH` mutation.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Output, Stdio},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use sha2::{Digest as _, Sha256};

use crate::engine::container_engine::{swap_test_engine, ContainerEngine, EngineFuture};

include!("mock_engine/fixture.rs");
include!("mock_engine/cli.rs");
include!("mock_engine/cli_parsing.rs");
include!("mock_engine/compose_inputs.rs");
include!("mock_engine/engine.rs");
include!("mock_engine/engine_copy.rs");
include!("mock_engine/build.rs");
include!("mock_engine/execution.rs");
include!("mock_engine/compose.rs");
include!("mock_engine/mounts.rs");
