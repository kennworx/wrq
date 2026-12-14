//! Test-only supervisor executable with a short TLC publication interval.
use std::{path::Path, time::Duration};

fn main() -> std::io::Result<()> {
    let args: Vec<_> = std::env::args_os().collect();
    wrq_runner::exec_with_tlc_interval(
        Path::new(&args[2]),
        Path::new(&args[4]),
        Duration::from_millis(10),
    )
}
