use crate::client::{
    attempt_timing, main_service, queue_hold_note, queue_status_text, recovering_note, replay,
    switching_note, write_attempt_waits, write_jobs, write_jobs_detail,
};
use wrq_runner::{LogLine, Stream};

include!("client_tests/foreground_window.rs");
include!("client_tests/service_dispatch.rs");
include!("client_tests/image_operations.rs");
include!("client_tests/http_progress.rs");
include!("client_tests/http_completion.rs");
include!("client_tests/service_filter.rs");
include!("client_tests/foreground_replay.rs");
include!("client_tests/foreground_interrupt.rs");
include!("client_tests/status_records.rs");
include!("client_tests/attempt_timing.rs");
include!("client_tests/status_progress.rs");
include!("client_tests/checkpoint_advice.rs");
include!("client_tests/queue_and_streams.rs");
include!("client_tests/paused_outcomes.rs");
include!("client_tests/list_filters.rs");
include!("client_tests/runner_link.rs");
include!("client_tests/tla_summary.rs");
include!("client_tests/source_receipts.rs");
