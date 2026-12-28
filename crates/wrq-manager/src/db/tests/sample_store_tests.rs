use super::{ContainerId, Sample, SampleStore, SqliteSampleStore};
use crate::allocation_snapshot::{AllocationFigures, AllocationSnapshot};

include!("sample_store_tests/profiles_and_allocations.rs");
include!("sample_store_tests/sample_totals.rs");
include!("sample_store_tests/retention.rs");
include!("sample_store_tests/ingestion_and_settlement.rs");
include!("sample_store_tests/figures_and_storage_errors.rs");
