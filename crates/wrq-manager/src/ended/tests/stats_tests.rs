use crate::http_tests::Fixture;
use crate::meter::Wait;
use crate::stats::{cpu_count, numbers, percentile, size_rank, totals, Finished, Window};
use serde_json::{json, Value};

fn run(name: &str, outcome: &'static str, declared: f64, peak: f64, running_s: f64) -> Finished {
    Finished {
        id: format!("{name}-{outcome}"),
        kind: "container".into(),
        name: name.into(),
        size: "container".into(),
        project: "wrq".into(),
        forge_name: None,
        outcome: outcome.into(),
        ended_ms: 0,
        declared_gib: declared,
        cpus: 2,
        peak_gib: peak,
        peak_cpus: 1.5,
        running_s,
        cap_s: None,
        wait_s: Some(0.0),
        metered: true,
        used_cpu_s: 0.0,
        used_gib_s: 0.0,
    }
}

include!("stats_tests/sampled_totals.rs");
include!("stats_tests/numbers_and_windows.rs");
include!("stats_tests/ended_job_contracts.rs");
include!("stats_tests/paused_models_and_host_totals.rs");
