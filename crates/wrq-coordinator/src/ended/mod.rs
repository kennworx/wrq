pub(crate) mod duration_history;
pub(crate) mod ended_client_list;
#[allow(
    dead_code,
    reason = "the exec service switches to this reader in the next step"
)]
pub(crate) mod ended_exec_list;
pub(crate) mod ended_jobs;
pub(crate) mod ended_list;
pub(crate) mod ended_projection;
pub(crate) mod ended_read;
pub(crate) mod historical_cache;
#[cfg(test)]
#[path = "tests/historical_cache_tests.rs"]
pub(crate) mod historical_cache_tests;
pub mod historical_log;
#[cfg(test)]
#[path = "tests/historical_log_tests.rs"]
pub(crate) mod historical_log_tests;
pub(crate) mod history;
pub(crate) mod history_query;
#[cfg(test)]
#[path = "tests/history_query_tests.rs"]
pub(crate) mod history_query_tests;
pub(crate) mod history_retention;
#[cfg(test)]
#[path = "tests/history_retention_tests.rs"]
pub(crate) mod history_retention_tests;
#[cfg(test)]
#[path = "tests/history_tests.rs"]
pub(crate) mod history_tests;
pub(crate) mod level_facts;
#[cfg(test)]
#[path = "tests/level_facts_tests.rs"]
pub(crate) mod level_facts_tests;
pub(crate) mod run_figures;
#[cfg(test)]
#[path = "tests/run_figures_tests.rs"]
pub(crate) mod run_figures_tests;
pub(crate) mod stats;
pub(crate) mod stats_metrics;
#[cfg(test)]
#[path = "tests/stats_tests.rs"]
pub(crate) mod stats_tests;
