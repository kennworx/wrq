//! Mock engine stop timestamp, shared by polling and recovery tests.

use std::path::Path;
use wrq_runner::MockEngine;

/// Report a mock stop's finish one millisecond after the runner's saved request.
/// The runner deliberately gives a natural exit precedence on a timestamp tie.
pub(super) fn control(fake: &MockEngine, _attempt_dir: &Path) {
    fake.set_stop_finished_offset_ms(Some(1));
}
