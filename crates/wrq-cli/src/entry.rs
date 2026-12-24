//! Process entrypoint shared by the `wrq` and `wrqd` binaries.

use crate::{cli, config, http_transport, launcher, transport};
use std::process::ExitCode;

/// Parse CLI arguments, apply launcher/context wiring, and execute the selected command.
pub fn run_main() -> ExitCode {
    http_transport::start_process_timing();
    match cli::parse(std::env::args_os()) {
        Ok((command, context)) => {
            let use_launcher = match &command {
                cli::Command::Serve { .. } => true,
                cli::Command::Coordinate { .. } | cli::Command::Runner { .. } => {
                    launcher::has_volume_candidates(&transport::root())
                }
                _ => false,
            };
            if use_launcher {
                if let Some(code) = launcher::launch(&transport::root(), std::env::args_os()) {
                    return ExitCode::from(code);
                }
            }
            config::set_flag(context.as_deref());
            cli::run(&command, &mut std::io::stdout())
        }
        Err(err) => {
            let code = if err.use_stderr() { 64 } else { 0 };
            let _printed = err.print();
            ExitCode::from(code)
        }
    }
}
