use crate::state_archive::{filter, Selection};
use std::{
    fs,
    io::{self, Cursor},
    path::PathBuf,
    time::{Duration, Instant},
};

include!("state_archive_tests/archive_deadlines.rs");
include!("state_archive_tests/legacy_links.rs");
include!("state_archive_tests/selected_discovery.rs");
include!("state_archive_tests/selected_transfer.rs");
include!("state_archive_tests/tlc_selection.rs");
include!("state_archive_tests/copy_processes.rs");
