//! Two independent runner processes on the fake Docker. As in client.rs, the transport fixture
//! maps Docker-context exec to the corresponding local vm process; lifecycle calls use the fake.
#![expect(
    clippy::unwrap_used,
    reason = "fixture failures identify their call site and JSON fields have asserted shapes"
)]
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use wrq_manager::{Job, Request, Response, SqliteStore, Store};

#[path = "support/build_feed.rs"]
mod build_feed;

include!("pool/fixture.rs");
include!("pool/restart_resume.rs");
include!("pool/image_admission.rs");
include!("pool/runner_observation.rs");
