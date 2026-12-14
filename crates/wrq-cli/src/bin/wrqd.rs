//! The `wrqd` server binary.

use std::process::ExitCode;

fn main() -> ExitCode {
    wrq_cli::run_main()
}
