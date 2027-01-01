//! Manager, runner and supervisor process commands.
//! Builds runner configuration and dispatches local services with signal handling.

use super::{
    archive_limits, fs, resolve_coordinate_options, resolve_host, resolve_runner_link_options,
    transport, Arc, AtomicBool, BufReader, Command, Context, Duration, Path, Result, Write,
};

#[cfg(test)]
#[path = "../tests/service_tests.rs"]
mod tests;

fn lease_grace_ms() -> Result<u64> {
    const LEASE_GRACE: Duration = Duration::from_mins(11);
    let grace = Duration::from_secs(transport::number(
        "WRQ_RECONNECT_SECS",
        LEASE_GRACE.as_secs(),
    )?);
    Ok(u64::try_from(grace.as_millis()).unwrap_or(u64::MAX))
}

pub(super) fn service_command(
    command: &Command,
    out: &mut impl Write,
    stop: &AtomicBool,
) -> Result<u8> {
    let shutdown = wrq_manager::ServiceShutdown {
        flag: stop,
        signals: &[signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM],
    };
    match command {
        Command::Exec { directory, engines } => {
            wrq_runner::exec(directory, engines)?;
            Ok(0)
        }
        Command::PlacementExpiry { state_dir, once } => {
            wrq_runner::run_placement_expiry(state_dir, *once, stop)?;
            Ok(0)
        }
        Command::SplitState {
            source,
            output,
            pool,
            host,
        } => {
            wrq_manager::split_state(source, output, pool, host)?;
            writeln!(out, "Split prepared in {}", output.display())?;
            Ok(0)
        }
        Command::Coordinate {
            pool,
            archive_cap,
            listen_runners,
            auth_token_file,
            auth_token_openbao,
            auth_token,
        } => {
            let root = transport::root();
            let (loaded_pool, quic, peer) = resolve_coordinate_options(
                &root,
                pool.as_deref(),
                *listen_runners,
                auth_token_file.as_deref(),
                auth_token_openbao.as_deref(),
                auth_token.as_deref(),
            )?;
            wrq_manager::serve_pool_with_options(
                &root,
                loaded_pool,
                lease_grace_ms()?,
                archive_limits(*archive_cap),
                quic,
                peer,
                shutdown,
            )?;
            Ok(0)
        }
        Command::Runner {
            config,
            host,
            timeout_cap,
            archive_cap,
            manager,
            manager_iroh,
            iroh_key_file,
            iroh_relay,
            enrollment_credential_file,
            auth_token_file,
            auth_token_openbao,
            auth_token,
            manager_cert_sha256,
        } => {
            let host = resolve_host(host.as_deref(), false)?;
            let parsed = wrq_core::HostConfig::parse(&fs::read_to_string(config)?)
                .map_err(|error| anyhow::anyhow!("host config {}: {error}", config.display()))?;
            let topology = wrq_manager::cpu_discovery::runner_topology(&parsed);
            let root = transport::root();
            let quic = resolve_runner_link_options(
                &root,
                &parsed,
                *manager,
                manager_iroh.as_deref(),
                iroh_key_file.as_deref(),
                iroh_relay.as_deref(),
                enrollment_credential_file.as_deref(),
                auth_token_file.as_deref(),
                auth_token_openbao.as_deref(),
                auth_token.as_deref(),
                manager_cert_sha256.as_deref(),
            )?;
            wrq_manager::serve_runner_with_quic(
                &root,
                runner_config_for_host(
                    host,
                    &parsed,
                    topology,
                    Some(Duration::from_secs(*timeout_cap)),
                ),
                archive_limits(*archive_cap),
                quic,
                shutdown,
            )?;
            Ok(0)
        }
        Command::Vm { verb } => {
            wrq_manager::proxy(
                &transport::root(),
                verb,
                BufReader::new(std::io::stdin()),
                out,
            )?;
            Ok(0)
        }
        Command::Serve {
            config,
            host,
            archive_cap,
        } => {
            let host = resolve_host(host.as_deref(), true)?;
            serve(config, &host, *archive_cap, transport::interrupt())
        }
        _ => unreachable!("only service commands are dispatched here"),
    }
}

/// Build a `RunnerConfig` from a parsed `HostConfig` for both `wrqd runner` and `wrqd serve`.
pub(crate) fn runner_config_for_host(
    host: String,
    parsed: &wrq_core::HostConfig,
    topology: wrq_core::CpuTopology,
    timeout_cap: Option<Duration>,
) -> wrq_runner::RunnerConfig {
    let mut config = wrq_runner::RunnerConfig {
        host,
        build: parsed.build.clone(),
        tla_cpus: parsed.home(wrq_core::Side::Tla).to_vec(),
        image_names: wrq_runner::RunnerConfig::image_references(parsed),
        optional_image_names: wrq_runner::RunnerConfig::optional_image_references(parsed),
        job_image: parsed.only_forgejo().map(|forge| forge.job_image.clone()),
        image_keep_versions: parsed.image_keep_versions,
        image_keep_base_versions: parsed.image_keep_base_versions,
        retention_age: parsed.retention.attempts,
        archive_retention_age: parsed.retention.archives,
        image_sweep_interval_secs: parsed.image_sweep_interval_secs,
        image_count_warn: parsed.image_count_warn,
        image_inspect_batch: parsed.image_inspect_batch,
        image_job_min_age_secs: parsed.image_job_min_age_secs,
        image_teardown_grace_secs: parsed.image_teardown_grace_secs,
        image_prepared_min_age_secs: parsed.image_prepared_min_age_secs,
        topology: Some(topology),
        disk_device: parsed.disk.device.clone(),
        scratch_dir: parsed.storage.scratch_dir.clone(),
        shared_volumes: parsed.storage.shared_volumes.clone(),
        log_dir: parsed.logs.dir.clone(),
        supervisor: supervisor(),
        engine_stall_after: parsed.contact.silent_after,
        ..Default::default()
    };
    if let Some(cap) = timeout_cap {
        config.timeout_cap = cap;
    }
    config
}

/// Serve this host: the queue, the runner and the page, until `stop`. SIGHUP reads the host config
/// again, as `wrq reload` does; both switch to a newer version in the volume, by `exec` in place.
fn serve(config: &Path, host: &str, archive_cap: u64, stop: &Arc<AtomicBool>) -> Result<u8> {
    let parsed = wrq_core::HostConfig::parse(&fs::read_to_string(config)?)
        .map_err(|error| anyhow::anyhow!("host config {}: {error}", config.display()))?;
    let topology = wrq_manager::cpu_discovery::runner_topology(&parsed);
    let runner = runner_config_for_host(host.to_owned(), &parsed, topology, None);
    eprintln!(
        "wrq: running version {}",
        wrq_core::short_version(&wrq_manager::running_version())
    );
    let hangup = Arc::new(AtomicBool::new(false));
    let signal = signal_hook::flag::register(signal_hook::consts::SIGHUP, Arc::clone(&hangup))?;
    let served = wrq_manager::serve(
        &transport::root(),
        parsed,
        runner,
        lease_grace_ms()?,
        wrq_manager::ArchiveLimits {
            compressed: archive_cap,
            expanded: archive_cap.saturating_mul(8),
        },
        stop,
        Some(&wrq_manager::Reload {
            path: fs::canonicalize(config)?,
            requested: &hangup,
        }),
    );
    signal_hook::low_level::unregister(signal);
    match served.context("runner service")? {
        Some(switch) => Err(switch.exec(std::env::args_os())),
        None => Ok(0),
    }
}

/// This `wrq`, which the runner installs as every TLA and Quint job's supervisor. Only a
/// Linux binary runs in a job's container; elsewhere the engine image keeps its own.
fn supervisor() -> Option<std::path::PathBuf> {
    if let Some(path) = std::env::var_os("WRQ_SUPERVISOR_BIN").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(path));
    }
    std::env::current_exe()
        .ok()
        .filter(|_| cfg!(target_os = "linux"))
}
