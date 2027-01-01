//! The `wrqd` server binary.

use std::process::ExitCode;

fn main() -> ExitCode {
    // Deploy needs authenticated progress even before the service socket is available.
    if std::env::args_os().skip(1).eq(["--startup-evidence"]) {
        let root = std::env::var_os("WRQ_ROOT").unwrap_or_else(|| "/var/lib/wrq".into());
        let Some(report) = wrq_manager::Startup::read(std::path::Path::new(&root)) else {
            return ExitCode::FAILURE;
        };
        return if serde_json::to_writer(std::io::stdout().lock(), &report).is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    wrq_cli::run_main()
}
