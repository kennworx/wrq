use super::{backfill_batch, next_batch, pending, select, write_batch, Backfill, EndedJobFilter};
use crate::{SqliteStore, Store};
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, collections::BTreeMap, path::Path, time::Duration};
use wrq_runner::{Outcome, Phase};

include!("ended_jobs_tests/migration_and_backfill.rs");
include!("ended_jobs_tests/schema_ten_parity.rs");
include!("ended_jobs_tests/projection_values.rs");
include!("ended_jobs_tests/legacy_history.rs");
