//! Foreground ownership, log replay and the agents' command behavior.
//! Dispatches commands to focused client domains while sharing transport helpers.
use crate::{
    cli::{
        ClientCommand, Command, ConfigCommand, ForgejoCommand, GiteaCommand, GithubCommand,
        ImageBuildCommand, ImagesCommand, JobArgs, LsArgs, MgrCommand, QueueCommand, TlaCommand,
    },
    config, install, source, transport,
};
use anyhow::{Context, Result};
use std::{
    borrow::Cow,
    fs,
    io::{BufReader, Write},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use wrq_core::UnixMillis;
use wrq_manager::{Request, Submission};
use wrq_runner::{LogLine, Outcome, PauseKind, Stream};

pub(crate) fn execute(command: &Command, out: &mut impl Write) -> Result<u8> {
    let stop = Arc::clone(transport::interrupt());
    let sigint = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop))?;
    let sigterm = signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&stop))?;
    let result = execute_with_stop(command, out, &stop);
    signal_hook::low_level::unregister(sigint);
    signal_hook::low_level::unregister(sigterm);
    result
}

pub(crate) fn execute_with_stop(
    command: &Command,
    out: &mut impl Write,
    stop: &AtomicBool,
) -> Result<u8> {
    match command {
        Command::Tla { command } => tla(command, out, stop),
        Command::Queue { command } => queue(command, out),
        Command::Update {
            build_only,
            command,
        } => crate::update::run(command.as_ref(), *build_only, out, stop),
        Command::Images { command } => execute_images(command, out),
        Command::Client(command) => client(command, out),
        Command::Mgr {
            command: MgrCommand::Id { pool },
        } => {
            writeln!(out, "{}", wrq_manager::mgr_id(pool)?)?;
            Ok(0)
        }
        Command::Exec { .. }
        | Command::Coordinate { .. }
        | Command::SplitState { .. }
        | Command::Runner { .. }
        | Command::PlacementExpiry { .. }
        | Command::Vm { .. }
        | Command::Serve { .. } => service_command(command, out, stop),
        Command::Run(args) | Command::Submit(args) => {
            submit(args, is_foreground(command), out, stop)
        }
        Command::SourceDigest(args) => source_digest(args, out),
        Command::Wait {
            id,
            replay,
            sidecars,
            summary,
            json,
        } => wait_command(id, *replay, *sidecars, *summary, *json, out, stop),
        Command::Ls(args) => list("ls", &args.scope, Some(args), None, out),
        Command::Status(args) => status(args, out),
        Command::Cancel {
            id,
            all,
            project,
            manager,
        } => cancel(id.as_deref(), *all, project.as_deref(), manager, out),
        Command::Priority { id, priority } => set_priority(id, *priority, out),
        Command::Forgejo {
            command: ForgejoCommand::Check { config },
        } => forgejo_check(config, out),
        Command::Login { provider } => login(provider.as_deref(), out),
        Command::Logout => logout(out),
        Command::Reload => {
            let switching = switching_note(transport::call(&Request::new("reload"))?.switching_to);
            writeln!(out, "host config reloaded{switching}")?;
            Ok(0)
        }
        // Only `version --runner` gets here; the client's own line is printed without a runner.
        Command::Version { all, long, .. } => runner_version(*all, *long, out),
    }
}

pub(crate) fn is_foreground(command: &Command) -> bool {
    matches!(command, Command::Run(_))
}

pub(crate) fn switching_note(version: Option<String>) -> String {
    version.map_or_else(String::new, |version| {
        format!("; switching to version {version}")
    })
}

fn now() -> UnixMillis {
    UnixMillis::from_millis(wrq_runner::clock::now_ms())
}

/// A span of seconds as `45s`, `3m05s` or `2h10m`.
fn span(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m{:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h{:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

fn archive_limits(compressed: u64) -> wrq_manager::ArchiveLimits {
    wrq_manager::ArchiveLimits {
        compressed,
        expanded: compressed.saturating_mul(8),
    }
}

mod control;
use control::{cancel, manager_credential, set_priority};
mod http_replay;
#[cfg(test)]
pub(crate) use http_replay::http_wait;
#[cfg(test)]
pub(crate) use http_replay::http_wait_with_lease;
use http_replay::http_wait_with_lease_inner;
#[cfg(test)]
pub(crate) use http_replay::{http_job_with, FirstReplay, LeaseFailure};
pub(crate) use http_replay::{http_wait_allowed, main_service, replay, wait_request};
mod images;
use images::execute_images;
#[cfg(test)]
pub(crate) use images::{adoption_with, images_prune_inventory_with, images_prune_with};
mod job_list;
#[cfg(test)]
pub(crate) use job_list::write_jobs;
#[cfg(test)]
pub(crate) use job_list::{
    attempt_timing, forgejo_note, listed, next_ls_command, write_attempt_waits, write_jobs_detail,
};
use job_list::{list, status};
pub(crate) use job_list::{recovering_note, write_image_reports, written_size};
mod local;
use local::{client, forgejo_check, login, logout};
mod model;
pub(crate) use model::build_tla_summary;
use model::tla;
mod outcome;
#[cfg(test)]
pub(crate) use outcome::explain_outcome;
pub(crate) use outcome::job_explanation;
mod queue;
use queue::queue;
pub(crate) use queue::queue_hold_note;
#[cfg(test)]
pub(crate) use queue::{elastic_targets_text, queue_status_text};
mod runner_link;
#[cfg(test)]
pub(crate) use runner_link::resolve_coordinate_pool;
#[cfg(test)]
pub(crate) use runner_link::{
    default_runner_platform, parse_hex_sha256, resolve_quic_auth_token, resolve_socket_addr,
    resolve_socket_addr_from,
};
pub(crate) use runner_link::{
    resolve_coordinate_options, resolve_host, resolve_runner_link_options,
};
mod runner_status;
use runner_status::{runner_usage, runner_version};
mod service;
#[cfg(test)]
pub(crate) use service::runner_config_for_host;
use service::service_command;
mod submission;
pub(crate) use submission::source_digest;
use submission::submit;
#[cfg(test)]
pub(crate) use submission::{
    check_expected_source_sha256, submit_json_record, verify_submit_receipt, with_lease_window,
};
mod wait;
pub(crate) use wait::wait;
#[cfg(test)]
pub(crate) use wait::wait_with_err;
use wait::{interrupted, wait_command, wait_with_request_inner};

#[cfg(test)]
#[path = "tests/runner_usage_tests.rs"]
mod runner_usage_tests;
