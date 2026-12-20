//! Foreground ownership, log replay and the agents' command behavior.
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
    time::{Duration, Instant},
};
use wrq_coordinator::{Request, Submission};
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
            writeln!(out, "{}", wrq_coordinator::mgr_id(pool)?)?;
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

fn image_build(
    command: &ImageBuildCommand,
    target: &str,
    host: Option<&str>,
    out: &mut impl Write,
) -> Result<u8> {
    let mut request = match command {
        ImageBuildCommand::Status => Request::new("images-build-status"),
        ImageBuildCommand::Stop { key } => {
            let mut request = Request::new("images-build-stop");
            request.id = Some(key.clone());
            request
        }
    };
    request.host = host.map(str::to_owned);
    writeln!(out, "{}", transport::image_build(&request, target)?)?;
    Ok(0)
}

fn clean_job_images(
    yes: bool,
    engine_quiescent: bool,
    min_age: Option<u64>,
    out: &mut impl Write,
) -> Result<u8> {
    let mut request = Request::new(if yes && engine_quiescent {
        "images-apply-job-clean"
    } else {
        "images-clean-job"
    });
    request.engine_quiescent = engine_quiescent;
    request.min_age_s = min_age;
    images_prune_with(false, false, out, || transport::image_cleanup(&request))
}

fn service_command(command: &Command, out: &mut impl Write, stop: &AtomicBool) -> Result<u8> {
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
            wrq_coordinator::split_state(source, output, pool, host)?;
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
            wrq_coordinator::serve_pool_with_options(
                &root,
                loaded_pool,
                transport::number("WRQ_RECONNECT_SECS", transport::LEASE_SECONDS)?
                    .saturating_mul(1000),
                archive_limits(*archive_cap),
                quic,
                peer,
                stop,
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
            let topology = wrq_coordinator::cpu_discovery::runner_topology(&parsed);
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
            wrq_coordinator::serve_runner_with_quic(
                &root,
                wrq_runner::RunnerConfig {
                    host,
                    build: parsed.build.clone(),
                    image_names: wrq_runner::RunnerConfig::image_references(&parsed),
                    optional_image_names: wrq_runner::RunnerConfig::optional_image_references(
                        &parsed,
                    ),
                    job_image: parsed.only_forgejo().map(|forge| forge.job_image.clone()),
                    image_keep_versions: parsed.image_keep_versions,
                    image_keep_base_versions: parsed.image_keep_base_versions,
                    retention_age: Duration::from_secs(parsed.retention.attempts),
                    archive_retention_age: Duration::from_secs(parsed.retention.archives),
                    image_sweep_interval_secs: parsed.image_sweep_interval_secs,
                    image_count_warn: parsed.image_count_warn,
                    image_inspect_batch: parsed.image_inspect_batch,
                    image_job_min_age_secs: parsed.image_job_min_age_secs,
                    image_teardown_grace_secs: parsed.image_teardown_grace_secs,
                    image_prepared_min_age_secs: parsed.image_prepared_min_age_secs,
                    topology: Some(topology),
                    timeout_cap: Duration::from_secs(*timeout_cap),
                    disk_device: parsed.disk.device.clone(),
                    scratch_dir: parsed.storage.scratch_dir.clone(),
                    shared_volumes: parsed.storage.shared_volumes.clone(),
                    log_dir: parsed.logs.dir.clone(),
                    supervisor: supervisor(),
                    ..Default::default()
                },
                archive_limits(*archive_cap),
                quic,
                stop,
            )?;
            Ok(0)
        }
        Command::Vm { verb } => {
            wrq_coordinator::proxy(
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

pub(crate) fn is_foreground(command: &Command) -> bool {
    matches!(command, Command::Run(_))
}

pub(crate) fn default_runner_platform() -> &'static str {
    #[cfg(target_arch = "aarch64")]
    {
        "linux/arm64"
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        "linux/amd64"
    }
}

pub(crate) fn resolve_host(flag: Option<&str>, default_local: bool) -> Result<String> {
    let raw = flag
        .map(str::to_owned)
        .or_else(|| std::env::var("WRQ_HOST").ok());
    if let Some(value) = raw {
        let trimmed = value.trim();
        anyhow::ensure!(!trimmed.is_empty(), "host name must not be empty");
        return Ok(trimmed.to_owned());
    }
    if default_local {
        return Ok("local".to_owned());
    }
    anyhow::bail!("runner requires --host or WRQ_HOST")
}

#[cfg(test)]
pub(crate) fn resolve_coordinate_pool(
    root: &Path,
    pool: Option<&Path>,
    listen_runners: Option<std::net::SocketAddr>,
    auth_token_file: Option<&Path>,
    auth_token_openbao: Option<&str>,
    auth_token: Option<&str>,
) -> Result<(wrq_core::Pool, Option<wrq_coordinator::QuicPoolOptions>)> {
    let (loaded_pool, quic, _) = resolve_coordinate_options(
        root,
        pool,
        listen_runners,
        auth_token_file,
        auth_token_openbao,
        auth_token,
    )?;
    Ok((loaded_pool, quic))
}

pub(crate) fn resolve_coordinate_options(
    root: &Path,
    pool: Option<&Path>,
    listen_runners: Option<std::net::SocketAddr>,
    auth_token_file: Option<&Path>,
    auth_token_openbao: Option<&str>,
    auth_token: Option<&str>,
) -> Result<(
    wrq_core::Pool,
    Option<wrq_coordinator::QuicPoolOptions>,
    Option<wrq_coordinator::PeerRuntimeConfig>,
)> {
    let listen_addr = resolve_socket_addr(listen_runners, "WRQ_LISTEN_RUNNERS")?;
    let (loaded_pool, iroh_pool, peer_cfg) = match pool {
        Some(path) => {
            let configured = wrq_coordinator::load_configured_pool(path)?;
            let needs_iroh =
                !configured.host_identities.is_empty() || !configured.elastic_groups.is_empty();
            let has_peers = !configured.peers.is_empty();
            anyhow::ensure!(
                !(needs_iroh && has_peers),
                "pool cannot combine iroh runner hosts/[[elastic]] with [[peers]] on one [mgr] identity yet"
            );
            let secret_key = wrq_coordinator::load_mgr_secret_key(path, false)?;
            let peer_cfg = if has_peers {
                let key = secret_key
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("[[peers]] requires a [mgr] section"))?;
                Some(wrq_coordinator::PeerRuntimeConfig::from_configured_pool(
                    key,
                    &configured,
                ))
            } else {
                None
            };
            let iroh = secret_key.filter(|_| needs_iroh).map(|secret_key| {
                let enrollment = if configured.elastic_groups.is_empty() {
                    None
                } else {
                    let initial = load_persisted_enrolled_hosts(root);
                    let static_hosts = configured.pool.hosts.keys().cloned().collect();
                    let audience = secret_key.public().to_string();
                    Some(std::sync::Arc::new(
                        wrq_coordinator::EnrollmentAuthority::new(
                            configured.elastic_groups,
                            static_hosts,
                            std::sync::Arc::new(wrq_coordinator::GceJwtVerifier::new()),
                            initial,
                            audience,
                        )
                        .with_spill_order(configured.spill_order),
                    ))
                };
                wrq_coordinator::IrohPoolOptions {
                    secret_key,
                    relay: configured.iroh_relay,
                    host_identities: configured.host_identities,
                    enrollment,
                }
            });
            (configured.pool, iroh, peer_cfg)
        }
        None => {
            anyhow::ensure!(
                listen_addr.is_some(),
                "coordinate requires --pool and/or --listen-runners"
            );
            (wrq_core::Pool::empty(100), None, None)
        }
    };
    let quic = if listen_addr.is_some() || iroh_pool.is_some() {
        let context = if listen_addr.is_some() {
            "--listen-runners"
        } else {
            "iroh runner hosts"
        };
        let auth_token =
            resolve_quic_auth_token(auth_token_file, auth_token_openbao, auth_token, context)?;
        Some(wrq_coordinator::QuicPoolOptions {
            listen_addr,
            iroh: iroh_pool,
            auth_token,
        })
    } else {
        None
    };
    Ok((loaded_pool, quic, peer_cfg))
}

fn load_persisted_enrolled_hosts(root: &Path) -> wrq_coordinator::EnrolledHosts {
    use wrq_coordinator::Store as _;
    let db = root.join("state.sqlite");
    if !db.is_file() {
        return wrq_coordinator::EnrolledHosts::default();
    }
    wrq_coordinator::SqliteStore::open(&db)
        .ok()
        .and_then(|store| store.load().ok().flatten())
        .map(|state| state.enrolled_hosts)
        .unwrap_or_default()
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors Command::Runner CLI link flags"
)]
pub(crate) fn resolve_runner_link_options(
    root: &Path,
    parsed: &wrq_core::HostConfig,
    manager: Option<std::net::SocketAddr>,
    manager_iroh: Option<&str>,
    iroh_key_file: Option<&Path>,
    iroh_relay: Option<&str>,
    enrollment_credential_file: Option<&Path>,
    auth_token_file: Option<&Path>,
    auth_token_openbao: Option<&str>,
    auth_token: Option<&str>,
    manager_cert_sha256: Option<&str>,
) -> Result<Option<wrq_coordinator::QuicRunnerOptions>> {
    let manager_addr = resolve_socket_addr(manager, "WRQ_MANAGER_ADDR")?;
    let manager_iroh_id = manager_iroh
        .map(str::to_owned)
        .or_else(|| std::env::var("WRQ_MANAGER_IROH").ok())
        .filter(|v| !v.trim().is_empty());
    anyhow::ensure!(
        !(manager_addr.is_some() && manager_iroh_id.is_some()),
        "--manager and --manager-iroh are mutually exclusive"
    );
    let kinds = vec![
        wrq_core::JobKind::Container,
        wrq_core::JobKind::Tla,
        wrq_core::JobKind::Quint,
    ];
    if let Some(raw_id) = manager_iroh_id {
        return resolve_iroh_runner_options(
            root,
            parsed,
            &raw_id,
            iroh_key_file,
            iroh_relay,
            enrollment_credential_file,
            auth_token_file,
            auth_token_openbao,
            auth_token,
            kinds,
        )
        .map(Some);
    }
    let Some(manager_addr) = manager_addr else {
        return Ok(None);
    };
    let auth_token =
        resolve_quic_auth_token(auth_token_file, auth_token_openbao, auth_token, "--manager")?;
    let cert_pin = manager_cert_sha256
        .map(str::to_owned)
        .or_else(|| std::env::var("WRQ_MANAGER_CERT_SHA256").ok());
    let expected_cert_sha256 = cert_pin.as_deref().map(parse_hex_sha256).transpose()?;
    Ok(Some(wrq_coordinator::QuicRunnerOptions {
        manager_addr: Some(manager_addr),
        iroh: None,
        auth_token,
        expected_cert_sha256,
        host_config: Some(parsed.clone()),
        platform: default_runner_platform().to_owned(),
        kinds,
    }))
}

#[expect(
    clippy::too_many_arguments,
    reason = "iroh runner link options extracted from resolve_runner_link_options"
)]
fn resolve_iroh_runner_options(
    root: &Path,
    parsed: &wrq_core::HostConfig,
    raw_id: &str,
    iroh_key_file: Option<&Path>,
    iroh_relay: Option<&str>,
    enrollment_credential_file: Option<&Path>,
    auth_token_file: Option<&Path>,
    auth_token_openbao: Option<&str>,
    auth_token: Option<&str>,
    kinds: Vec<wrq_core::JobKind>,
) -> Result<wrq_coordinator::QuicRunnerOptions> {
    let auth_token = resolve_quic_auth_token(
        auth_token_file,
        auth_token_openbao,
        auth_token,
        "--manager-iroh",
    )?;
    let manager_id: wrq_coordinator::IrohEndpointId = raw_id
        .trim()
        .parse()
        .with_context(|| format!("invalid --manager-iroh endpoint ID {raw_id:?}"))?;
    let key_path = iroh_key_file
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::var_os("WRQ_IROH_KEY_FILE")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from)
        })
        .unwrap_or_else(|| root.join("runner-iroh.key"));
    if let Some(parent) = key_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let secret_key = wrq_coordinator::load_runner_secret_key(&key_path, true)?;
    eprintln!("wrq: runner iroh endpoint identity {}", secret_key.public());
    let relay_raw = iroh_relay
        .map(str::to_owned)
        .or_else(|| std::env::var("WRQ_IROH_RELAY").ok())
        .unwrap_or_else(|| "default".to_owned());
    let relay = wrq_coordinator::IrohRelayConfig::parse(&relay_raw)?;
    let enrollment_credential = read_enrollment_credential(enrollment_credential_file)?;
    Ok(wrq_coordinator::QuicRunnerOptions {
        manager_addr: None,
        iroh: Some(wrq_coordinator::IrohRunnerOptions {
            manager_addr: wrq_coordinator::IrohEndpointAddr::from(manager_id),
            secret_key,
            relay,
            enrollment_credential,
        }),
        auth_token,
        expected_cert_sha256: None,
        host_config: Some(parsed.clone()),
        platform: default_runner_platform().to_owned(),
        kinds,
    })
}

fn read_enrollment_credential(explicit: Option<&Path>) -> Result<Option<String>> {
    let env_path = std::env::var_os("WRQ_ENROLLMENT_CREDENTIAL_FILE")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let Some(path) = explicit.map(Path::to_path_buf).or(env_path) else {
        return Ok(None);
    };
    let text = fs::read_to_string(&path)
        .with_context(|| format!("read enrollment credential {}", path.display()))?;
    Ok(Some(text.trim().to_owned()).filter(|s| !s.is_empty()))
}

pub(crate) fn resolve_socket_addr(
    flag: Option<std::net::SocketAddr>,
    env_var: &str,
) -> Result<Option<std::net::SocketAddr>> {
    resolve_socket_addr_from(flag, std::env::var(env_var).ok().as_deref(), env_var)
}

pub(crate) fn resolve_socket_addr_from(
    flag: Option<std::net::SocketAddr>,
    env_value: Option<&str>,
    env_var: &str,
) -> Result<Option<std::net::SocketAddr>> {
    if let Some(addr) = flag {
        return Ok(Some(addr));
    }
    match env_value.map(str::trim).filter(|raw| !raw.is_empty()) {
        Some(raw) => {
            Ok(Some(raw.parse().with_context(|| {
                format!("invalid {env_var} socket address `{raw}`")
            })?))
        }
        None => Ok(None),
    }
}

pub(crate) fn resolve_quic_auth_token(
    token_file: Option<&Path>,
    openbao_spec: Option<&str>,
    inline_token: Option<&str>,
    flag_name: &str,
) -> Result<String> {
    let env_file = std::env::var_os("WRQ_RUNNER_QUIC_TOKEN_FILE").map(std::path::PathBuf::from);
    if let Some(path) = token_file.or(env_file.as_deref()) {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("read QUIC auth token file {}", path.display()))?;
        let trimmed = raw.trim();
        anyhow::ensure!(
            !trimmed.is_empty(),
            "QUIC auth token file {} is empty",
            path.display()
        );
        return Ok(trimmed.to_owned());
    }
    let env_openbao = std::env::var("WRQ_RUNNER_QUIC_TOKEN_OPENBAO").ok();
    if let Some(spec) = openbao_spec.or(env_openbao.as_deref()) {
        return wrq_coordinator::fetch_kv2_from_env(spec);
    }
    if let Some(token) = inline_token
        .map(str::to_owned)
        .or_else(|| std::env::var("WRQ_RUNNER_QUIC_TOKEN").ok())
    {
        let trimmed = token.trim();
        anyhow::ensure!(!trimmed.is_empty(), "QUIC auth token must not be empty");
        return Ok(trimmed.to_owned());
    }
    anyhow::bail!(
        "{flag_name} requires --auth-token-file, --auth-token-openbao, WRQ_RUNNER_QUIC_TOKEN_FILE, or WRQ_RUNNER_QUIC_TOKEN_OPENBAO"
    )
}

pub(crate) fn parse_hex_sha256(hex: &str) -> Result<[u8; 32]> {
    let trimmed = hex.trim();
    anyhow::ensure!(
        trimmed.len() == 64 && trimmed.is_ascii(),
        "manager-cert-sha256 must be 64 hex characters"
    );
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(trimmed.as_bytes().chunks_exact(2)) {
        let text = std::str::from_utf8(pair)?;
        *slot = u8::from_str_radix(text, 16)
            .with_context(|| format!("invalid hex byte `{text}` in manager-cert-sha256"))?;
    }
    Ok(out)
}

pub(crate) fn switching_note(version: Option<String>) -> String {
    version.map_or_else(String::new, |version| {
        format!("; switching to version {version}")
    })
}

/// `wrq forgejo check`: 0 when the registration and the API token are good, else 1.
fn forgejo_check(config: &Path, out: &mut impl Write) -> Result<u8> {
    let parsed = wrq_core::HostConfig::parse(&fs::read_to_string(config)?)
        .map_err(|error| anyhow::anyhow!("host config {}: {error}", config.display()))?;
    let forgejo = parsed
        .only_forgejo()
        .context("forgejo check needs exactly one [forges.<name>] table")?;
    Ok(u8::from(!wrq_coordinator::forgejo_check::check(
        forgejo, out,
    )?))
}

/// `wrq github check`: inspect one configured GitHub forge without starting jobs.
fn github_check(
    config: &Path,
    pool_host: Option<(&Path, &str)>,
    name: Option<&str>,
    out: &mut impl Write,
) -> Result<u8> {
    let (config, accept) = match pool_host {
        Some((pool, host)) => wrq_coordinator::host_policy(pool, host)?,
        None => (config.to_path_buf(), None),
    };
    let parsed = wrq_core::HostConfig::parse(&fs::read_to_string(config)?)?;
    let mut forges = parsed.forges.iter().filter_map(|(key, forge)| match forge {
        wrq_core::ForgeConfig::Github(config) if name.is_none_or(|name| name == key) => {
            Some(config)
        }
        _ => None,
    });
    let github = forges.next().context("no matching GitHub table")?;
    anyhow::ensure!(
        forges.next().is_none(),
        "select a GitHub table with --forge"
    );
    wrq_coordinator::github::check(github, accept, out)?;
    Ok(0)
}

fn execute_images(command: &ImagesCommand, out: &mut impl Write) -> Result<u8> {
    match command {
        ImagesCommand::Build {
            target,
            host,
            command,
        } => image_build(command, target, host.as_deref(), out),
        ImagesCommand::CleanJobImages {
            yes,
            engine_quiescent,
            min_age,
        } => clean_job_images(*yes, *engine_quiescent, *min_age, out),
        ImagesCommand::Prune {
            yes,
            json,
            host,
            adopt_unlabelled,
            base_images,
            min_age,
            dangling,
            preview_file,
            from_preview,
            clear_fence,
            clear_intake,
            ..
        } => {
            if let Some(id) = clear_intake.as_ref().or(clear_fence.as_ref()) {
                let mut request = Request::new(if clear_intake.is_some() {
                    "images-base-clear-intake"
                } else {
                    "images-base-clear"
                });
                request.host.clone_from(host);
                request.id = Some(id.clone());
                images_prune_with(false, *json, out, || transport::image_preview(&request))
            } else if *adopt_unlabelled {
                adoption_files(
                    *yes,
                    *json,
                    *min_age,
                    *dangling,
                    host.as_deref(),
                    preview_file.as_deref(),
                    from_preview.as_deref(),
                    out,
                )
            } else if *base_images {
                let mut request = Request::new(if *yes {
                    "images-base-prune"
                } else {
                    "images-base-plan"
                });
                request.host.clone_from(host);
                if *yes {
                    let id = uuid::Uuid::new_v4().simple().to_string();
                    eprintln!("wrq: base image prune request {id} (fence IDs: {id}-1, {id}-2, …)");
                    request.id = Some(id);
                }
                images_prune_with(false, *json, out, || transport::image_preview(&request))
            } else {
                images_prune(*yes, *json, host.as_deref(), out)
            }
        }
    }
}

fn login_url(base: &str, provider: Option<&str>) -> String {
    let mut url = format!("{base}/auth/login?mode=cli");
    if let Some(name) = provider {
        url.push_str("&provider=");
        url.push_str(name);
    }
    url
}

fn login_subject(body: &str) -> Result<String> {
    let info: serde_json::Value = serde_json::from_str(body)?;
    Ok(info
        .get("email")
        .and_then(serde_json::Value::as_str)
        .or_else(|| info.get("sub").and_then(serde_json::Value::as_str))
        .unwrap_or("authenticated user")
        .to_owned())
}

fn verify_login_token(base: &str, token: &str) -> Result<String> {
    let agent = wrq_coordinator::http_tls::agent_builder()
        .timeout(std::time::Duration::from_secs(10))
        .build();
    let reply = agent
        .get(&format!("{base}/auth/me"))
        .set("Authorization", &format!("Bearer {token}"))
        .call();
    let body = match reply {
        Ok(response) => response.into_string()?,
        Err(ureq::Error::Status(401, _)) => anyhow::bail!("token rejected by {base}/auth/me (401)"),
        Err(error) => anyhow::bail!("failed to verify token with {base}/auth/me: {error}"),
    };
    login_subject(&body)
}

fn read_login_token(out: &mut impl Write) -> Result<String> {
    write!(out, "Paste the token shown in the browser: ")?;
    out.flush()?;
    let mut token = String::new();
    std::io::stdin().read_line(&mut token)?;
    let trimmed = token.trim();
    if trimmed.is_empty() {
        anyhow::bail!("no token entered");
    }
    Ok(trimmed.to_owned())
}

fn login_base_url() -> Result<String> {
    let settings = crate::config::effective()?;
    let base = settings.url.value.trim().trim_end_matches('/');
    if base.is_empty() {
        anyhow::bail!("WRQ_URL (or `wrq config set url <url>`) is required to log in");
    }
    Ok(base.to_owned())
}

fn save_verified_login(base: &str, token: &str, out: &mut impl Write) -> Result<u8> {
    let who = verify_login_token(base, token)?;
    let path = crate::config::save_auth_token(token)?;
    let display = path.display();
    writeln!(out, "signed in as {who} (token saved to {display})")?;
    Ok(0)
}

fn login(provider: Option<&str>, out: &mut impl Write) -> Result<u8> {
    let base = login_base_url()?;
    let url = login_url(&base, provider);
    writeln!(out, "Open this URL in your browser to sign in:\n  {url}\n")?;
    let token = read_login_token(out)?;
    save_verified_login(&base, &token, out)
}

fn logout(out: &mut impl Write) -> Result<u8> {
    if crate::config::clear_auth_token()? {
        writeln!(out, "signed out (saved token removed)")?;
    } else {
        writeln!(out, "already signed out")?;
    }
    Ok(0)
}

/// The commands about this machine's client.
fn client(command: &ClientCommand, out: &mut impl Write) -> Result<u8> {
    match command {
        ClientCommand::Github {
            command:
                GithubCommand::Check {
                    config,
                    pool,
                    host,
                    forge,
                },
        } => github_check(
            config,
            pool.as_deref().zip(host.as_deref()),
            forge.as_deref(),
            out,
        ),
        ClientCommand::Gitea {
            command:
                GiteaCommand::Check {
                    api_url,
                    token_file,
                },
        } => Ok(u8::from(!wrq_coordinator::gitea::check(
            api_url, token_file, out,
        )?)),
        ClientCommand::Hosts { json } => crate::hosts::run(*json, out),
        ClientCommand::Config { command } => config(command, out),
        ClientCommand::SelfUpdate { to } => install::self_update(to.as_deref(), out),
        ClientCommand::Install { to } => install::install(to.as_deref(), out),
    }
}

/// `wrq config show|set|check`: the client's own settings, which need no runner.
fn config(command: &ConfigCommand, out: &mut impl Write) -> Result<u8> {
    match command {
        ConfigCommand::Show { json } => config::show(&config::effective()?, *json, out).map(|()| 0),
        ConfigCommand::Check => config::check(&config::effective()?, out),
        ConfigCommand::Set { key, value } => {
            let path = config::config_path(&|name| std::env::var(name).ok())
                .context("no config path: set XDG_CONFIG_HOME or HOME")?;
            config::set(&path, key, value)?;
            writeln!(out, "{key} = {value} (written to {})", path.display())?;
            Ok(0)
        }
    }
}

/// `wrq status`: the jobs, or with `--runner` what the runner uses of its own.
fn status(args: &crate::cli::StatusArgs, out: &mut impl Write) -> Result<u8> {
    if args.runner {
        let reply = transport::call(&Request::new("version"))?;
        if args.scope.json {
            serde_json::to_writer(&mut *out, &reply)?;
            writeln!(out)?;
            Ok(0)
        } else {
            runner_usage(out, &reply)
        }
    } else {
        list("status", &args.scope, None, args.id.as_deref(), out)
    }
}

/// `wrq status --runner`: what the runner process uses of its own, as the runner reads it.
fn runner_usage(out: &mut impl Write, reply: &wrq_coordinator::Response) -> Result<u8> {
    if let Some(version) = &reply.runner_version {
        writeln!(
            out,
            "runner {} (protocol {})",
            wrq_core::short_version(version),
            reply.version
        )?;
    }
    match reply.runner_usage {
        Some(usage) => writeln!(out, "{}", usage.line())?,
        None => writeln!(out, "runner use is not readable on this runner")?,
    }
    if let Some(cpu) = &reply.runner_cpu {
        writeln!(
            out,
            "CPU excluding child processes (thread samples may miss short-lived threads):"
        )?;
        write_cpu_time(out, "process total", &cpu.process)?;
        for thread in &cpu.threads {
            write_cpu_time(out, &thread.name, &thread.cpu)?;
        }
    } else {
        writeln!(
            out,
            "runner CPU report not available on this platform or runner"
        )?;
    }
    if let Some(rows) = &reply.http_route_costs {
        writeln!(
            out,
            "HTTP handler costs since start (latencies are approximate):"
        )?;
        write_route_costs(out, rows)?;
    }
    if let Some(minute) = &reply.runner_usage_minute {
        write_usage_minute(out, minute, now_ms())?;
    }
    Ok(0)
}

fn write_usage_minute(
    out: &mut dyn Write,
    minute: &wrq_api::types::RunnerUsageMinute,
    now: u64,
) -> std::io::Result<()> {
    let age = span(now.saturating_sub(minute.ts_ms.saturating_add(60_000)) / 1000);
    let gauge = |value: Option<u64>| value.map_or_else(|| "unknown".into(), |n| n.to_string());
    writeln!(
        out,
        "Runner usage minute (ended {age} ago, build {}):",
        minute.build
    )?;
    writeln!(
        out,
        "process: {} CPU ms, {} MiB RSS, {} threads, {} open connections, {} waiting, {} running",
        minute.process_cpu_ms,
        gauge(minute.rss_mib),
        minute.threads,
        gauge(minute.open_connections),
        gauge(minute.queue_waiting),
        gauge(minute.queue_running)
    )?;
    for group in &minute.thread_groups {
        writeln!(
            out,
            "{}: {} CPU ms, {} threads",
            group.thread, group.cpu_ms, group.threads
        )?;
    }
    write_route_costs(out, &minute.paths)
}

fn write_route_costs(
    out: &mut dyn Write,
    rows: &[wrq_api::types::HttpRouteCost],
) -> std::io::Result<()> {
    writeln!(
        out,
        "{:<34} {:>6} {:>12} {:>14} {:>14} {:>12} {:>12}",
        "ROUTE", "CLASS", "REQUESTS", "CPU_US", "BYTES", "P50_US", "P99_US"
    )?;
    for row in rows {
        writeln!(
            out,
            "{:<34} {:>6} {:>12} {:>14} {:>14} {:>12} {:>12}",
            row.route,
            row.status_class,
            row.requests,
            row.cpu_us,
            row.response_bytes,
            row.p50_us,
            row.p99_us
        )?;
    }
    Ok(())
}

fn write_cpu_time(
    out: &mut impl Write,
    name: &str,
    cpu: &wrq_coordinator::CpuTime,
) -> std::io::Result<()> {
    let seconds = |ms| format!("{}.{:03} s", ms / 1000, ms % 1000);
    let minute = cpu.minute_cpu_millis.map_or_else(
        || "last minute unavailable".to_owned(),
        |ms| format!("{} last minute", seconds(ms)),
    );
    writeln!(
        out,
        "{name}: {} since start, {minute}",
        seconds(cpu.cpu_millis)
    )
}

#[cfg(test)]
#[path = "tests/runner_usage_tests.rs"]
mod runner_usage_tests;

/// `wrq version --runner`: the version the runner runs, and a note while it reconciles its start.
fn runner_version(all: bool, long: bool, out: &mut impl Write) -> Result<u8> {
    let reply = transport::call(&Request::new(if all { "versions" } else { "version" }))?;
    let display = |full: String| {
        if long {
            full
        } else {
            wrq_core::short_version(&full).into_owned()
        }
    };
    let version = display(reply.runner_version.unwrap_or_default());
    writeln!(out, "runner {version} (protocol {})", reply.version)?;
    if !reply.progress.is_empty() {
        writeln!(out, "startup: {}", reply.progress)?;
    }
    write_image_reports(out, &reply.image_reports)?;
    if all {
        if let Some(note) = &reply.runner_pruning {
            writeln!(out, "{note}")?;
        }
        for entry in reply
            .runner_versions
            .context("runner does not report volume versions")?
        {
            let protocol = entry
                .protocol
                .map_or_else(|| "unknown".to_owned(), |v| v.to_string());
            let schema = entry
                .ledger_schema
                .map_or_else(|| "unknown".to_owned(), |v| v.to_string());
            let bad = entry
                .bad
                .map_or_else(String::new, |why| format!("; bad: {why}"));
            let skipped = entry
                .skipped
                .map_or_else(String::new, |why| format!("; skipped: {why}"));
            writeln!(
                out,
                "{} (protocol {protocol}, ledger_schema {schema}){bad}{skipped}",
                display(entry.version)
            )?;
        }
    }
    if let Some(jobs) = reply.recovering {
        eprintln!("{}", recovering_note(jobs, reply.recovery_checked));
    }
    if let Some(note) = reply
        .runner_sha256
        .as_deref()
        .and_then(install::behind_note)
    {
        eprintln!("{note}");
    }
    Ok(0)
}

/// Serve this host: the queue, the runner and the page, until `stop`. SIGHUP reads the host config
/// again, as `wrq reload` does; both switch to a newer version in the volume, by `exec` in place.
fn serve(config: &Path, host: &str, archive_cap: u64, stop: &Arc<AtomicBool>) -> Result<u8> {
    let parsed = wrq_core::HostConfig::parse(&fs::read_to_string(config)?)
        .map_err(|error| anyhow::anyhow!("host config {}: {error}", config.display()))?;
    let topology = wrq_coordinator::cpu_discovery::runner_topology(&parsed);
    let runner = wrq_runner::RunnerConfig {
        host: host.to_owned(),
        build: parsed.build.clone(),
        tla_cpus: parsed.home(wrq_core::Side::Tla).to_vec(),
        image_names: wrq_runner::RunnerConfig::image_references(&parsed),
        optional_image_names: wrq_runner::RunnerConfig::optional_image_references(&parsed),
        job_image: parsed.only_forgejo().map(|forge| forge.job_image.clone()),
        image_keep_versions: parsed.image_keep_versions,
        image_keep_base_versions: parsed.image_keep_base_versions,
        retention_age: Duration::from_secs(parsed.retention.attempts),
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
        ..Default::default()
    };
    eprintln!(
        "wrq: running version {}",
        wrq_core::short_version(&wrq_coordinator::running_version())
    );
    let hangup = Arc::new(AtomicBool::new(false));
    let signal = signal_hook::flag::register(signal_hook::consts::SIGHUP, Arc::clone(&hangup))?;
    let served = wrq_coordinator::serve(
        &transport::root(),
        parsed,
        runner,
        transport::number("WRQ_RECONNECT_SECS", transport::LEASE_SECONDS)?.saturating_mul(1000),
        wrq_coordinator::ArchiveLimits {
            compressed: archive_cap,
            expanded: archive_cap.saturating_mul(8),
        },
        stop,
        Some(&wrq_coordinator::Reload {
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

fn tla(command: &TlaCommand, out: &mut impl Write, stop: &AtomicBool) -> Result<u8> {
    let (verb, id) = match command {
        TlaCommand::Runs(args) => return crate::history::runs(args, out),
        TlaCommand::Series { run } => return crate::history::series(run, out),
        TlaCommand::Trace { id, json } => return tla_trace_command(id, *json, out, stop),
        TlaCommand::Check(args) => return tla_check_command(args, out, stop),
        TlaCommand::Resume { id, .. } => ("resume", id),
        TlaCommand::Pause { id, .. } => ("pause", id),
        TlaCommand::Freeze { id } => ("freeze", id),
        TlaCommand::Unfreeze { id } => ("unfreeze", id),
        TlaCommand::Hold { id, .. } => ("hold", id),
        TlaCommand::Release { id } => ("release", id),
    };
    let mut request = Request::new(verb);
    request.id = Some(id.clone());
    if let TlaCommand::Pause { manager, .. } | TlaCommand::Resume { manager, .. } = command {
        request.worktree = Some(source::identify(&std::env::current_dir()?)?.1.worktree);
        request.manager_credential = manager_credential(manager);
    }
    match command {
        TlaCommand::Resume {
            size,
            timeout,
            memory,
            ..
        } => {
            request.resume = Some(wrq_coordinator::Resume {
                size: *size,
                timeout_secs: timeout.map(|timeout| timeout.duration().as_secs()),
                memory_mib: memory.map(|memory| memory.bytes().div_ceil(1 << 20)),
            });
        }
        TlaCommand::Hold { reason, .. } => request.reason.clone_from(reason),
        _ => {}
    }
    transport::call(&request)?;
    // `resume` has always printed the id alone; the other controls say what was asked.
    if verb == "resume" {
        writeln!(out, "{id}")?;
    } else {
        writeln!(out, "{id} {verb}")?;
    }
    Ok(0)
}

fn adoption_files(
    yes: bool,
    json: bool,
    min_age_s: u64,
    dangling: bool,
    host: Option<&str>,
    preview_file: Option<&Path>,
    from_preview: Option<&Path>,
    out: &mut impl Write,
) -> Result<u8> {
    use std::os::unix::fs::OpenOptionsExt;
    let (ids, preview_host) = if yes {
        let path = from_preview.context("--yes requires --from-preview")?;
        let preview: wrq_runner::AdoptionPreview =
            serde_json::from_reader(fs::File::open(path).context("cannot open preview file")?)
                .context("malformed preview file")?;
        let preview_host = preview
            .host
            .as_deref()
            .context("preview has no host: regenerate the preview with this client")?;
        if let Some(host) = host {
            anyhow::ensure!(
                preview_host == host,
                "preview host {preview_host} differs from --host {host}"
            );
        }
        anyhow::ensure!(
            preview.min_age_s == min_age_s && preview.dangling == dangling,
            "preview policy differs from the supplied flags"
        );
        anyhow::ensure!(
            preview.images.iter().all(|image| !image.id.is_empty()
                && !image.names.is_empty()
                && image.names.iter().all(|name| !name.is_empty())),
            "malformed preview file"
        );
        (
            Some(preview.images.into_iter().map(|image| image.id).collect()),
            preview.host,
        )
    } else {
        (None, None)
    };
    adoption_with(yes, json, min_age_s, dangling, out, |request| {
        let mut request = Request::new(&request.verb);
        request.min_age_s = Some(min_age_s);
        request.dangling = dangling;
        request.image_ids = ids;
        request.host = preview_host.or_else(|| host.map(str::to_owned));
        let mut response = transport::call(&request)?;
        if let Some(path) = preview_file {
            let mut preview = response
                .adoption_preview
                .take()
                .context("unsupported: runner does not support preview files")?;
            preview.host = response.host.clone();
            let file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .context("cannot create preview file")?;
            serde_json::to_writer(file, &preview).context("cannot write preview file")?;
        }
        Ok(response)
    })
}

pub(crate) fn adoption_with(
    yes: bool,
    json: bool,
    min_age_s: u64,
    dangling: bool,
    out: &mut impl Write,
    call: impl FnOnce(&Request) -> Result<wrq_coordinator::Response>,
) -> Result<u8> {
    let mut request = Request::new(if yes {
        "images-adopt-host"
    } else {
        "images-inventory"
    });
    request.min_age_s = Some(min_age_s);
    request.dangling = dangling;
    let reply = call(&request).map_err(|error| {
        if error
            .to_string()
            .contains("unknown vm verb images-adopt-host")
        {
            anyhow::anyhow!("unsupported: runner does not support unlabelled image adoption")
        } else {
            error
        }
    })?;
    if yes {
        let report = reply
            .adopt_report
            .context("unsupported: runner does not support unlabelled image adoption")?;
        if json {
            writeln!(out, "{}", serde_json::to_string(&report)?)?;
        } else {
            for id in &report.removed {
                writeln!(out, "removed {id}")?;
            }
            for (id, reason) in &report.skipped {
                writeln!(out, "skipped {id}: {reason}")?;
            }
            for (id, reason) in &report.failed {
                writeln!(out, "failed {id}: {reason}")?;
            }
        }
        Ok(u8::from(!report.failed.is_empty()))
    } else {
        let inventory = reply
            .image_inventory
            .context("runner returned no image inventory")?;
        if json {
            writeln!(out, "{}", serde_json::to_string(&inventory)?)?;
        } else {
            write!(out, "{inventory}")?;
        }
        Ok(0)
    }
}

fn images_prune(yes: bool, json: bool, host: Option<&str>, out: &mut impl Write) -> Result<u8> {
    images_prune_inventory_with(
        yes,
        json,
        out,
        || {
            let mut request = Request::new("images-plan");
            request.host = host.map(str::to_owned);
            transport::call(&request)
        },
        || {
            let mut request = Request::new("images-inventory");
            request.host = host.map(str::to_owned);
            transport::call(&request)
        },
    )
}

pub(crate) fn images_prune_inventory_with(
    yes: bool,
    json: bool,
    out: &mut impl Write,
    managed: impl FnOnce() -> Result<wrq_coordinator::Response>,
    inventory: impl FnOnce() -> Result<wrq_coordinator::Response>,
) -> Result<u8> {
    let mut text = Vec::new();
    let code = images_prune_with(yes, json, &mut text, managed)?;
    if yes {
        return Ok(code);
    }
    let inventory = inventory()?
        .image_inventory
        .context("runner returned no image inventory")?;
    if json {
        let managed: Option<serde_json::Value> = if text.is_empty() {
            None
        } else {
            Some(serde_json::from_slice(&text)?)
        };
        writeln!(
            out,
            "{}",
            serde_json::json!({"managed": managed, "inventory": inventory})
        )?;
    } else {
        out.write_all(&text)?;
        write!(out, "{inventory}")?;
    }
    Ok(code)
}

pub(crate) fn images_prune_with(
    yes: bool,
    json: bool,
    out: &mut impl Write,
    call: impl FnOnce() -> Result<wrq_coordinator::Response>,
) -> Result<u8> {
    if yes {
        eprintln!("error: image pruning is not available yet");
        return Ok(2);
    }
    let reply = match call() {
        Err(error)
            if error
                .downcast_ref::<transport::RemoteFault>()
                .is_some_and(|fault| {
                    fault
                        .message
                        .starts_with("error: image retention metadata is not recorded yet")
                }) =>
        {
            eprintln!("{error}");
            return Ok(2);
        }
        result => result?,
    };
    let plan = reply.image_plan.context("runner returned no image plan")?;
    if json {
        writeln!(out, "{}", serde_json::to_string(&plan)?)?;
    } else {
        write!(out, "{}", plan.text)?;
    }
    if let Some(error) = reply.error {
        eprintln!("wrq: {error}");
    }
    Ok(reply.code)
}

fn queue(command: &QueueCommand, out: &mut impl Write) -> Result<u8> {
    let mut request = Request::new(match command {
        QueueCommand::Hold { .. } => "queue-hold",
        QueueCommand::Release => "queue-release",
        QueueCommand::Status => "queue-status",
    });
    if let QueueCommand::Hold { reason } = command {
        request.reason.clone_from(reason);
    }
    let reply = transport::call(&request)?;
    if *command == QueueCommand::Status {
        let drain = reply.drain.unwrap_or_default();
        write!(
            out,
            "{}",
            queue_status_text(reply.queue_hold.as_ref(), &drain, now_ms())
        )?;
        if !reply.progress.is_empty() {
            writeln!(out, "{}", reply.progress)?;
        }
        if let Some(reason) = reply.head_waiting {
            writeln!(out, "{reason}")?;
        }
        if let Some(memory) = reply.head_memory_split {
            writeln!(out, "queue head memory: {memory}")?;
        }
        if !reply.elastic_targets.is_empty() {
            write!(out, "{}", elastic_targets_text(&reply.elastic_targets))?;
        }
        return Ok(0);
    }
    match reply.queue_hold {
        Some(hold) => writeln!(out, "{}", queue_hold_note(&hold, now_ms())),
        None => writeln!(out, "queue released"),
    }?;
    Ok(0)
}

fn now_ms() -> u64 {
    wrq_runner::clock::now_ms()
}

/// What `status` and `queue hold` say while the whole queue is held: since when (UTC), how long,
/// and why. The time of day is enough with the age beside it.
pub(crate) fn queue_hold_note(hold: &wrq_core::QueueHold, now_ms: u64) -> String {
    let since = hold.since_ms / 1000;
    let ago = (now_ms / 1000).saturating_sub(since);
    let age = match ago {
        0..=59 => format!("{ago}s"),
        60..=3599 => format!("{}m", ago / 60),
        _ => format!("{}h {}m", ago / 3600, ago % 3600 / 60),
    };
    let reason = if hold.reason.is_empty() {
        String::new()
    } else {
        format!(": {}", hold.reason)
    };
    format!(
        "queue held since {:02}:{:02}:{:02} UTC ({age} ago){reason}",
        since % 86400 / 3600,
        since % 3600 / 60,
        since % 60
    )
}

/// A span of seconds as `45s`, `3m05s` or `2h10m`.
fn span(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m{:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h{:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// What `wrq queue status` prints: the hold, then what a restart waits for, the running jobs with
/// their time left against their cap. The cap is the longest a job runs, and most end sooner.
pub(crate) fn queue_status_text(
    hold: Option<&wrq_core::QueueHold>,
    drain: &wrq_coordinator::DrainView,
    now_ms: u64,
) -> String {
    let mut lines = vec![hold.map_or_else(
        || "queue not held".to_owned(),
        |hold| queue_hold_note(hold, now_ms),
    )];
    lines.push(if drain.jobs.is_empty() {
        "nothing is running: a restart loses no job".to_owned()
    } else if drain.jobs.iter().any(|job| job.cap_s == 0) {
        format!("{} running; no finite idle bound", drain.jobs.len())
    } else {
        format!(
            "{} running; the hosts are idle within {}",
            drain.jobs.len(),
            span(drain.idle_in_s)
        )
    });
    lines.extend(drain.jobs.iter().map(|job| {
        if job.cap_s == 0 {
            return format!(
                "{} {} on {}: ran {}, no time cap",
                job.id,
                job.name,
                job.host,
                span(job.running_s)
            );
        }
        format!(
            "{} {} on {}: ran {} of {}, {} left",
            job.id,
            job.name,
            job.host,
            span(job.running_s),
            span(job.cap_s),
            span(job.left_s)
        )
    }));
    lines.join("\n") + "\n"
}

/// Render dry-run elastic group sizing targets for `wrq queue status`.
pub(crate) fn elastic_targets_text(targets: &[wrq_api::types::ElasticGroupTarget]) -> String {
    let mut out = String::new();
    for target in targets {
        let mode = if target.dry_run { "dry-run" } else { "live" };
        let cap_note = if target.spending_cap_reached {
            ", cap reached"
        } else {
            ""
        };
        out.push_str(&format!(
            "elastic {} ({mode}): desired {} (serving {}, draining {}, bounds {}..={}, unmet {}, {:.1}/{}h{cap_note}, {})\n",
            target.group,
            target.desired_hosts,
            target.serving_hosts,
            target.draining_hosts,
            target.min_hosts,
            target.max_hosts,
            target.unmet_jobs,
            target.host_hours_used_today,
            target.max_host_hours_per_day,
            target.reason,
        ));
    }
    out
}

fn manager_credential(
    args: &crate::cli::ManagerArgs,
) -> Option<wrq_coordinator::ManagerCredential> {
    args.manager_credential
        .clone()
        .or_else(|| std::env::var_os("WRQ_MANAGER_CREDENTIAL_FILE").map(Into::into))
        .as_deref()
        .and_then(wrq_coordinator::ManagerCredential::read)
}

fn cancel(
    id: Option<&str>,
    all: bool,
    project: Option<&str>,
    manager: &crate::cli::ManagerArgs,
    out: &mut impl Write,
) -> Result<u8> {
    let mut request = Request::new(if all { "cancel-all" } else { "cancel" });
    request.manager_credential = manager_credential(manager);
    anyhow::ensure!(
        !all || request.manager_credential.is_some(),
        "cancel --all requires a Manager credential\nManager credential absent or invalid"
    );
    request.id = id.map(str::to_owned);
    if let Some(project) = project {
        request.cancel_project = Some(project.to_owned());
    } else {
        request.worktree = Some(source::identify(&std::env::current_dir()?)?.1.worktree);
    }
    for job in transport::call(&request)?.jobs {
        writeln!(out, "{} {:?}", job.id, job.phase)?;
    }
    Ok(0)
}

fn archive_limits(compressed: u64) -> wrq_coordinator::ArchiveLimits {
    wrq_coordinator::ArchiveLimits {
        compressed,
        expanded: compressed.saturating_mul(8),
    }
}

pub(crate) fn source_digest(
    args: &crate::cli::SourceDigestArgs,
    out: &mut impl Write,
) -> Result<u8> {
    let cwd = match &args.dir {
        Some(dir) => dir.clone(),
        None => std::env::current_dir()?,
    };
    let (root, _) = source::identify(&cwd)?;
    let cap = transport::number("WRQ_ARCHIVE_CAP", 64 * 1024 * 1024)?;
    let pkg = source::package(&root, cap)?;
    if args.json {
        serde_json::to_writer(
            &mut *out,
            &serde_json::json!({
                "source_tree_sha256": pkg.source_tree_sha256,
                "archive_sha256": pkg.archive_sha256,
                "file_count": pkg.file_count,
            }),
        )?;
        writeln!(out)?;
    } else {
        writeln!(out, "source_tree_sha256: {}", pkg.source_tree_sha256)?;
        writeln!(out, "archive_sha256: {}", pkg.archive_sha256)?;
        writeln!(out, "files: {}", pkg.file_count)?;
    }
    Ok(0)
}

pub(crate) fn verify_submit_receipt(
    reply_job: Option<&wrq_coordinator::Job>,
    local_receipt: Option<&(String, String)>,
    require_ack: bool,
) -> Result<()> {
    let Some((local_archive, local_tree)) = local_receipt else {
        return Ok(());
    };
    let Some(job) = reply_job else {
        anyhow::ensure!(
            !require_ack,
            "coordinator did not return a job record to confirm --expect-source-sha256"
        );
        return Ok(());
    };
    match job.archive_sha256.as_deref() {
        Some(remote) => anyhow::ensure!(
            remote == local_archive,
            "coordinator archive_sha256 mismatch: expected {local_archive}, got {remote}"
        ),
        None => anyhow::ensure!(
            !require_ack,
            "coordinator did not acknowledge archive_sha256 for --expect-source-sha256"
        ),
    }
    match job.source_tree_sha256.as_deref() {
        Some(remote) => anyhow::ensure!(
            remote == local_tree,
            "coordinator source_tree_sha256 mismatch: expected {local_tree}, got {remote}"
        ),
        None => anyhow::ensure!(
            !require_ack,
            "coordinator did not acknowledge source_tree_sha256 for --expect-source-sha256"
        ),
    }
    Ok(())
}

pub(crate) fn submit_json_record(
    configuration: Option<String>,
    id: String,
    local_receipt: Option<(String, String)>,
) -> serde_json::Value {
    let mut record =
        serde_json::json!({"configuration": configuration, "path": configuration, "id": id});
    if let Some((archive_sha256, source_tree_sha256)) = local_receipt {
        if let Some(obj) = record.as_object_mut() {
            obj.insert("archive_sha256".into(), serde_json::json!(archive_sha256));
            obj.insert(
                "source_tree_sha256".into(),
                serde_json::json!(source_tree_sha256),
            );
        }
    }
    record
}

fn submit_configuration(args: &JobArgs, submission: &Submission) -> Result<Option<String>> {
    if args.json
        && wrq_core::JobFile::parse(&submission.job_file)?.kind(&submission.name)?
            == wrq_core::Kind::Tla
    {
        Ok(submission
            .tla
            .as_ref()
            .map(|input| input.configuration.clone()))
    } else {
        Ok(None)
    }
}

fn submit(args: &JobArgs, foreground: bool, out: &mut impl Write, stop: &AtomicBool) -> Result<u8> {
    if let Some(id) = &args.from {
        return submit_from(id, args.size, out);
    }
    let submissions = prepare(args, foreground)?;
    let mut records = Vec::new();
    for prepared in submissions {
        let submission = prepared.submission;
        let local_receipt = prepared.receipt;
        let configuration = submit_configuration(args, &submission)?;
        let id = submission.id.clone();
        let worktree = submission.source.worktree.clone();
        let lease = submission.lease.clone();
        let mut request = Request::new("submit");
        request.submission = Some(with_lease_window(submission)?);
        let reply = match transport::call(&request) {
            Ok(reply) => reply,
            Err(error) => {
                if foreground && stop.load(Ordering::Relaxed) {
                    return Ok(interrupted(&id, true));
                }
                if args.json && !records.is_empty() {
                    serde_json::to_writer(&mut *out, &records)?;
                    writeln!(out)?;
                }
                return Err(error);
            }
        };
        verify_submit_receipt(
            reply.jobs.first(),
            local_receipt.as_ref(),
            args.expect_source_sha256.is_some(),
        )?;
        let lease = if reply
            .jobs
            .first()
            .is_some_and(|job| job.phase == wrq_runner::Phase::Ended)
        {
            None
        } else {
            lease
        };
        if foreground {
            let code = match wait(&id, lease, args.sidecars, out, stop) {
                Ok(code) => code,
                // Losing a wait reply does not mean the Job failed. Leave its lease to expire.
                Err(error) if error.is::<transport::ExecDeadline>() => return Err(error),
                Err(error) => {
                    let mut cancel = Request::new("cancel");
                    cancel.id = Some(id.clone());
                    cancel.worktree = Some(worktree);
                    if let Err(cancel_error) = transport::cancel_once(&cancel) {
                        eprintln!("wrq: job {id}: cancellation could not be delivered: {cancel_error}; the foreground lease will expire");
                    }
                    return Err(error);
                }
            };
            if code != 0 {
                return Ok(code);
            }
        } else if args.json {
            records.push(submit_json_record(configuration, id, local_receipt));
        } else {
            writeln!(out, "{id}")?;
        }
    }
    if args.json {
        serde_json::to_writer(&mut *out, &records)?;
        writeln!(out)?;
    }
    Ok(0)
}

pub(crate) fn with_lease_window(
    mut submission: wrq_coordinator::Submission,
) -> Result<wrq_coordinator::Submission> {
    if submission.lease.is_some() {
        // The lease already runs while submit's reply is in flight. After that,
        // allow initial replay (or the last successful renewal's reply), the first
        // failed renewal, and the final in-flight retry, plus two polls.
        let reconnect = transport::number("WRQ_RECONNECT_SECS", transport::RECONNECT_SECONDS)?;
        let call = transport::number("WRQ_CALL_SECS", transport::LEASE_CALL_SECONDS)?;
        let poll = transport::number("WRQ_POLL_MS", 500)?;
        submission.lease_window_ms = Some(
            reconnect
                .saturating_add(transport::submit_timeout_seconds(call))
                .saturating_add(call.saturating_mul(3))
                .saturating_mul(1000)
                .saturating_add(poll.saturating_mul(2)),
        );
    }
    Ok(submission)
}

fn set_priority(id: &str, priority: i32, out: &mut impl Write) -> Result<u8> {
    let mut request = Request::new("priority");
    request.id = Some(id.into());
    request.worktree = Some(source::identify(&std::env::current_dir()?)?.1.worktree);
    request.priority = Some(priority);
    transport::call(&request)?;
    writeln!(out, "{id} priority {priority}")?;
    Ok(0)
}
pub(crate) fn write_image_reports(
    out: &mut impl Write,
    reports: &std::collections::BTreeMap<String, wrq_core::ImageReport>,
) -> Result<()> {
    for (host, report) in reports {
        writeln!(out, "{host} images: {} ({} wrq-produced), {} bytes estimated (shared layers may count more than once)", report.count, report.wrq_count, report.total_bytes)?;
        let note = report
            .sweep_error
            .as_deref()
            .map_or_else(String::new, |error| format!("; {error}"));
        let (sweep_ms, removed) = (report.sweep_ms, report.removed);
        writeln!(
            out,
            "  last sweep: {sweep_ms} Unix ms; removed {removed}{note}"
        )?;
        if report.warn {
            writeln!(
                out,
                "  warning: image count {} exceeds image_count_warn ({})",
                report.count, report.count_warn
            )?;
        }
        if let Some(dangling) = report.dangling {
            writeln!(out, "  dangling: {dangling}")?;
        }
        if let Some(passes) = report.no_progress_passes {
            writeln!(
                out,
                "  consecutive over-limit sweeps with no removals: {passes}"
            )?;
        }
        for (reason, count) in &report.kept {
            writeln!(out, "  kept {count}: {reason}")?;
        }
    }
    Ok(())
}

fn write_status_image_reports(
    out: &mut impl Write,
    scope: &crate::cli::Scope,
    reply: &wrq_coordinator::Response,
) -> Result<()> {
    // Keep the machine-readable job list on stdout unchanged.
    if scope.json {
        write_image_reports(&mut std::io::stderr().lock(), &reply.image_reports)
    } else {
        write_image_reports(out, &reply.image_reports)
    }
}

fn list(
    verb: &str,
    scope: &crate::cli::Scope,
    filter: Option<&LsArgs>,
    id: Option<&str>,
    out: &mut impl Write,
) -> Result<u8> {
    let mut request = Request::new(verb);
    request.id = id.map(str::to_owned);
    if !scope.all {
        request.worktree = Some(source::identify(&std::env::current_dir()?)?.1.worktree);
    }
    if let Some(args) = filter {
        request.limit = args.limit.map(|limit| {
            if limit > 200 {
                eprintln!("wrq: limit {limit} capped at 200");
            }
            limit.min(200)
        });
        request.before.clone_from(&args.before);
    }
    let mut reply = transport::call(&request)?;
    if let Some(jobs) = reply.recovering {
        eprintln!("{}", recovering_note(jobs, reply.recovery_checked));
    }
    if verb == "status" {
        write_status_image_reports(out, scope, &reply)?;
        if let Some(status) = &reply.forgejo_status {
            eprintln!("{}", forgejo_note(status));
        }
        if let Some(hold) = &reply.queue_hold {
            eprintln!("wrq: {}", queue_hold_note(hold, now_ms()));
        }
        if let Some(omitted) = reply.omitted {
            let prefix = if scope.all { "wrq ls --all" } else { "wrq ls" };
            let hint = reply.next.as_ref().map_or_else(
                || prefix.to_owned(),
                |cursor| format!("{prefix} --before='{}'", cursor.replace('\'', "'\\''")),
            );
            eprintln!("wrq: status: {omitted} jobs omitted (output too large); use {hint}");
        } else if reply.truncated {
            eprintln!("wrq: status: level series omitted; use the job page for full progress");
        }
        if let Some(counts) = &reply.job_counts {
            let total: u64 = counts.values().sum();
            if total > reply.jobs.len() as u64 {
                eprintln!(
                    "wrq: status is truncated: showing {} of {total} jobs",
                    reply.jobs.len()
                );
            }
        }
    }
    let all_pages = filter.is_some_and(|args| args.all_pages);
    let mut snapshot_age_ms = reply.snapshot_age_ms;
    let mut jobs = std::mem::take(&mut reply.jobs);
    let mut seen = std::collections::HashSet::new();
    while all_pages && reply.next.is_some() {
        let next = reply.next.take().expect("continuation exists");
        anyhow::ensure!(
            seen.insert(next.clone()),
            "job-list cursor repeated: {next}"
        );
        request.before = Some(next);
        reply = transport::call(&request)?;
        snapshot_age_ms = snapshot_age_ms.max(reply.snapshot_age_ms);
        jobs.append(&mut reply.jobs);
    }
    if let ("ls", Some(age)) = (verb, snapshot_age_ms) {
        eprintln!("wrq: queue snapshot: {}s old", age / 1000);
    }
    let jobs: Vec<_> = jobs
        .into_iter()
        .filter(|job| id.is_none_or(|id| job.id == id))
        .filter(|job| filter.is_none_or(|args| listed(job, args)))
        .collect();
    write_listed_jobs(&jobs, verb, scope, id.is_some(), out)?;
    if let (Some(args), Some(next)) = (filter, &reply.next) {
        let more = format!("more: {}", next_ls_command(scope, args, next));
        if scope.json {
            eprintln!("{more}");
        } else {
            writeln!(out, "{more}")?;
        }
    }
    Ok(0)
}

pub(crate) fn next_ls_command(scope: &crate::cli::Scope, args: &LsArgs, next: &str) -> String {
    use std::fmt::Write as _;
    let mut command = String::from("wrq ls");
    for (enabled, flag) in [
        (scope.all, " --all"),
        (scope.json, " --json"),
        (args.paused, " --paused"),
        (args.at_cap, " --at-cap"),
    ] {
        if enabled {
            command.push_str(flag);
        }
    }
    if let Some(limit) = args.limit {
        write!(command, " --limit {}", limit.min(200)).expect("writing to a string");
    }
    if next
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || "-_./".contains(ch))
        && !next.is_empty()
        && !next.starts_with('-')
    {
        write!(command, " --before {next}").expect("writing to a string");
    } else {
        write!(command, " --before='{}'", next.replace('\'', "'\\''"))
            .expect("writing to a string");
    }
    command
}

pub(crate) fn forgejo_note(status: &str) -> String {
    format!("wrq: forgejo: {status}")
}

/// Text `--paused` includes cap stops; keep the existing JSON filter for scripts.
pub(crate) fn listed(job: &wrq_coordinator::Job, args: &LsArgs) -> bool {
    match job.pause_kind() {
        _ if !args.paused && !args.at_cap => true,
        Some(PauseKind::Cap) => args.at_cap || (args.paused && !args.scope.json),
        Some(_) => args.paused,
        // A job in the paused phase with no pause for outcome (the memory limit stopped it with a
        // kept checkpoint) waits for the owner too; the page lists it under Paused.
        None => args.paused && job.phase == wrq_runner::Phase::Paused,
    }
}

/// The phase column: a paused job says what it waits for (`Paused`, `AtCap`, or the system's own
/// `Interrupted` and `ResumeFailed`), any other job the phase.
fn phase_word(job: &wrq_coordinator::Job) -> String {
    if job.cleaning_up {
        return "Cleaning up".into();
    }
    match job.pause_kind() {
        Some(PauseKind::Cap) => "AtCap".into(),
        Some(PauseKind::Interrupted) => "Interrupted".into(),
        Some(PauseKind::ResumeFailed) => "ResumeFailed".into(),
        Some(PauseKind::Requested) | None => format!("{:?}", job.phase),
    }
}

/// The outcome column: the outcome, a pause by its text alone (its kind is in the phase column).
fn outcome_word(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Paused(pause) => format!("Paused({:?})", pause.text),
        other => format!("{other:?}"),
    }
}

/// What `status` and `ls` say while the service reconciles its start: not an error, and the list
/// that follows is what the ledger last knew.
pub(crate) fn recovering_note(jobs: usize, checked: Option<usize>) -> String {
    let progress = checked.map_or_else(String::new, |checked| {
        format!(" ({checked} of {jobs} checked)")
    });
    format!(
        "wrq: recovering: checking {jobs} running job{} against Docker{progress}; the list is the ledger's and may change",
        if jobs == 1 { "" } else { "s" }
    )
}

fn source_text(job: &wrq_coordinator::Job) -> String {
    let Some(source) = &job.forgejo else {
        let owner = job
            .source
            .owner
            .as_ref()
            .map_or_else(String::new, |owner| format!(" owner={owner:?}"));
        return format!("{} {}{owner}", job.source.project, job.source.worktree);
    };
    let mut text = source.forge_name.as_ref().map_or_else(
        || format!("{} {}", source.forge, source.project),
        |name| format!("{} {name}: {}", source.forge, source.project),
    );
    if let Some(commit) = &source.commit {
        text.push_str(" @ ");
        text.push_str(commit);
    }
    if let Some(run) = source.run {
        text.push_str(" · run ");
        text.push_str(&run.to_string());
    }
    if let Some(reference) = &source.r#ref {
        text.push_str(" (");
        text.push_str(reference);
        text.push(')');
    }
    if let Some(workflow) = &source.workflow_id {
        text.push_str(" · workflow ");
        text.push_str(workflow);
    }
    text.push_str(" · actor ");
    text.push_str(source.actor.as_deref().unwrap_or("(unverified)"));
    text.push_str(" · event ");
    text.push_str(source.event.as_deref().unwrap_or("(unknown)"));
    text
}

#[cfg(test)]
pub(crate) fn write_jobs(
    jobs: &[wrq_coordinator::Job],
    json: bool,
    out: &mut impl Write,
) -> Result<()> {
    write_jobs_detail(jobs, json, false, out)
}

fn write_listed_jobs(
    jobs: &[wrq_coordinator::Job],
    verb: &str,
    scope: &crate::cli::Scope,
    with_waits: bool,
    out: &mut impl Write,
) -> Result<()> {
    let full = verb == "status";
    if scope.json {
        if full {
            return write_jobs_detail(jobs, true, true, out);
        }
        let summaries: Vec<wrq_api::types::ClientJobSummary> = jobs
            .iter()
            .map(|job| serde_json::from_value(serde_json::to_value(job)?))
            .collect::<std::result::Result<_, _>>()?;
        serde_json::to_writer(&mut *out, &summaries)?;
        writeln!(out)?;
        return Ok(());
    }
    for job in jobs {
        write_jobs_detail(std::slice::from_ref(job), false, full, out)?;
        if let Some(Outcome::Paused(pause)) = &job.outcome {
            let lines = job
                .next_steps
                .clone()
                .unwrap_or_else(|| job.pause_next_steps(pause));
            for line in lines {
                writeln!(out, "  {line}")?;
            }
        }
        if with_waits {
            write_attempt_waits(job, out)?;
        }
    }
    Ok(())
}

pub(crate) fn write_attempt_waits(job: &wrq_coordinator::Job, out: &mut impl Write) -> Result<()> {
    for pair in job.attempts.windows(2) {
        let [first, second] = pair else { continue };
        if first.attempt.checked_add(1) != Some(second.attempt) {
            continue;
        }
        if let (Some(end), Some(start)) = (first.ended_at, second.started_at) {
            if let Some(ms) = start.checked_sub(end) {
                writeln!(out, "  waited {}", span(ms / 1000))?;
            }
        }
    }
    if let (Some(last), Some(current)) = (job.attempts.last(), job.attempt.as_ref()) {
        if u64::from(last.attempt) + 1 == job.attempt_number {
            if let Some(ms) = last
                .ended_at
                .and_then(|end| current.started_ms.checked_sub(end))
            {
                writeln!(out, "  waited {}", span(ms / 1000))?;
            }
        }
    }
    Ok(())
}

pub(crate) fn attempt_timing(job: &wrq_coordinator::Job, now: u64) -> Option<String> {
    if job.attempt_number == 0 {
        return None;
    }
    let current = job
        .attempts
        .iter()
        .find(|row| u64::from(row.attempt) == job.attempt_number);
    let current_s = current
        .map(|row| row.ran_s)
        .or_else(|| {
            job.attempt.as_ref().map(|attempt| {
                attempt
                    .ended_ms
                    .unwrap_or(now)
                    .saturating_sub(attempt.started_ms)
                    / 1000
            })
        })
        .or_else(|| (job.phase == wrq_runner::Phase::Queued).then_some(0))?;
    let prior = job
        .attempts
        .iter()
        .filter(|row| u64::from(row.attempt) < job.attempt_number);
    let mut count = 0_u64;
    let mut prior_s = 0_u64;
    let mut complete = true;
    for row in prior {
        complete &= u64::from(row.attempt) == count;
        count += 1;
        prior_s = prior_s.saturating_add(row.ran_s);
    }
    let total = if complete && count == job.attempt_number {
        span(prior_s.saturating_add(current_s))
    } else {
        "unknown".to_owned()
    };
    Some(format!(
        "attempt {}, running {} (total {})",
        job.attempt_number + 1,
        span(current_s),
        total
    ))
}

fn distinct_wait_reason<'a>(
    entries: &[wrq_coordinator::ClientWaiting],
    mut reason: &'a str,
) -> Option<Cow<'a, str>> {
    let mut distinct = String::new();
    for entry in entries {
        let qualifier = format!(" on {}", entry.host);
        if entry.full.ends_with(reason)
            || reason
                .strip_suffix(&qualifier)
                .is_some_and(|text| entry.full.ends_with(text))
        {
            reason = "";
            break;
        }
        let separator = format!("{qualifier}; ");
        if let Some((text, rest)) = reason.split_once(&separator) {
            // A differing host clause is kept, but must not prevent checking later hosts.
            if !entry.full.ends_with(text) {
                distinct.push_str(text);
                distinct.push_str(&separator);
            }
            reason = rest;
        }
    }
    if distinct.is_empty() {
        (!reason.is_empty()).then_some(Cow::Borrowed(reason))
    } else {
        if reason.is_empty() {
            distinct.truncate(distinct.len() - "; ".len());
        } else {
            distinct.push_str(reason);
        }
        Some(Cow::Owned(distinct))
    }
}

pub(crate) fn write_jobs_detail(
    jobs: &[wrq_coordinator::Job],
    json: bool,
    full: bool,
    out: &mut impl Write,
) -> Result<()> {
    if json {
        if full {
            status_json(jobs, now_ms(), out)?;
        } else {
            serde_json::to_writer(&mut *out, jobs)?;
        }
        writeln!(out)?;
    } else {
        for job in jobs {
            writeln!(
                out,
                "{} {} {}{}{} {}{}{}{}{}{}{}{}{}{}{}{}",
                job.id,
                job.name,
                phase_word(job),
                if !job.cleaning_up
                    && job.pause_requested
                    && matches!(
                        job.phase,
                        wrq_runner::Phase::Running | wrq_runner::Phase::Stopping
                    )
                {
                    " pausing"
                } else {
                    ""
                },
                if job.frozen && !job.cleaning_up {
                    " frozen".to_owned()
                } else {
                    job.held
                        .as_ref()
                        .map_or_else(String::new, |reason| match reason.as_str() {
                            "" => " held".to_owned(),
                            reason => format!(" held ({reason})"),
                        })
                },
                source_text(job),
                job.attempt
                    .as_ref()
                    .and_then(|attempt| attempt.scratch_dir.as_ref())
                    .map_or_else(String::new, |path| format!(" scratch={}", path.display())),
                if matches!(
                    job.phase,
                    wrq_runner::Phase::Running
                        | wrq_runner::Phase::Stopping
                        | wrq_runner::Phase::Ended
                ) {
                    let bytes = if job.phase == wrq_runner::Phase::Ended {
                        job.written_bytes
                    } else {
                        job.attempt
                            .as_ref()
                            .and_then(|attempt| attempt.usage.written_bytes)
                    };
                    format!(
                        " written {}",
                        bytes.map_or_else(|| "unknown".into(), written_size)
                    )
                } else {
                    String::new()
                },
                job.host.as_ref().map_or_else(String::new, |host| {
                    job.host_state.as_ref().map_or_else(
                        || format!(" host={host}"),
                        |state| format!(" host={host} ({state})"),
                    )
                }),
                pool_status(job, full),
                if matches!(job.contact, wrq_core::JobContact::LostContact { .. }) {
                    job.grace_left_secs.map_or_else(
                        || " lost contact".to_owned(),
                        |secs| format!(" lost contact ({secs}s left)"),
                    )
                } else {
                    String::new()
                },
                job.outcome
                    .as_ref()
                    .map_or_else(String::new, |o| format!(" {}", outcome_word(o))),
                if job.privileged_services.is_empty() {
                    String::new()
                } else {
                    format!(" privileged={}", job.privileged_services.join(","))
                },
                job.admitted
                    .as_ref()
                    .and_then(|admitted| admitted.cpu_rounding.as_ref())
                    .map_or_else(String::new, |text| format!(" - {text}")),
                job.progress
                    .as_ref()
                    .and_then(|progress| {
                        let original = progress.waiting_for.as_deref();
                        let distinct = original.and_then(|reason| {
                            distinct_wait_reason(job.waiting.as_deref().unwrap_or_default(), reason)
                        });
                        if original == distinct.as_deref() {
                            progress.describe()
                        } else {
                            let mut separate = progress.clone();
                            separate.waiting_for = distinct.map(Cow::into_owned);
                            separate.describe()
                        }
                    })
                    .map_or_else(String::new, |text| format!(" - {text}")),
                {
                    use std::fmt::Write as _;
                    let mut text = String::new();
                    for entry in job.waiting.iter().flatten() {
                        write!(
                            text,
                            " - {}: {}{}",
                            entry.host,
                            entry.full,
                            if entry.truncated { " [truncated]" } else { "" }
                        )?;
                    }
                    if job.waiting_truncated {
                        text.push_str(" - waiting details truncated");
                    }
                    text
                },
                attempt_timing(job, now_ms()).map_or_else(String::new, |text| {
                    job.attempt_lines.map_or_else(
                        || format!(" - {text}"),
                        |lines| format!(" - {text}, {lines} lines"),
                    )
                })
            )?;
            if full {
                write_status_cpu_note(job, out)?;
            }
        }
    }
    Ok(())
}

fn write_status_cpu_note(job: &wrq_coordinator::Job, out: &mut impl Write) -> Result<()> {
    let now = now_ms();
    if let Some(reason) = job.cpu_reading_reason(now) {
        if job.cpu_reading_partial(now) {
            writeln!(out, "  CPU: partial reading: {reason}")?;
        } else if let Some(ms) = job.cpu_reading_age_ms(now) {
            let label = if ms > 40_000 {
                "no reading, last"
            } else {
                "last reading"
            };
            writeln!(out, "  CPU: {label} {} s ago: {reason}", ms / 1000)?;
        } else {
            writeln!(out, "  CPU: no reading: {reason}")?;
        }
    }
    Ok(())
}

fn status_json(jobs: &[wrq_coordinator::Job], now: u64, out: &mut impl Write) -> Result<()> {
    use serde::ser::SerializeSeq as _;
    let mut serializer = serde_json::Serializer::new(out);
    let mut seq = serde::Serializer::serialize_seq(&mut serializer, Some(jobs.len()))?;
    for job in jobs {
        let age = job.cpu_reading_age_ms(now);
        if let Some(reason) = job.cpu_reading_reason(now) {
            let mut value = serde_json::to_value(job)?;
            let fields = value.as_object_mut().expect("job is an object");
            if job.cpu_reading_partial(now) {
                fields.insert("cpu_reading_partial".into(), true.into());
            } else if age.is_none_or(|ms| ms > 40_000) {
                fields.remove("meter"); // Older clients default a missing meter.
            }
            fields.insert("cpu_reading_reason".into(), reason.into());
            if let Some(ms) = age {
                fields.insert("cpu_reading_age_s".into(), (ms / 1000).into());
            }
            seq.serialize_element(&value)?;
        } else {
            seq.serialize_element(job)?;
        }
    }
    seq.end()?;
    Ok(())
}

fn pool_status(job: &wrq_coordinator::Job, full: bool) -> String {
    use std::fmt::Write as _;
    let Some(admitted) = job.admitted.as_ref().filter(|a| a.pool_size.is_some()) else {
        return String::new();
    };
    let pool = if admitted.pool_lent {
        "lent pool"
    } else {
        "pool"
    };
    let cpus = admitted.cpus;
    let unit = if cpus == 1 { "CPU" } else { "CPUs" };
    let mut text = format!(" {pool} limit {cpus} {unit}");
    if admitted.pool_lent
        && full
        && matches!(
            job.phase,
            wrq_runner::Phase::Running | wrq_runner::Phase::Stopping
        )
    {
        let placement = match job.lent_placement.as_deref() {
            Some("pending") => "pending",
            Some("lent") => "confirmed on lent TLA CPUs",
            Some("tests") => "confirmed on tests pool CPUs",
            _ => "unknown",
        };
        write!(text, " reserved · CPU placement: {placement}").expect("writing to a string");
    }
    if let Some(moved) = job.lent_move.as_ref().filter(|_| full) {
        let ids = moved
            .cpu_ids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        write!(
            text,
            " · lent pool moved at {} Unix ms to CPUs {ids}",
            moved.at_ms
        )
        .expect("writing to a string");
    }
    text
}

pub(crate) fn written_size(bytes: u64) -> String {
    for (unit, size) in [
        ("TiB", 1_u64 << 40),
        ("GiB", 1 << 30),
        ("MiB", 1 << 20),
        ("KiB", 1 << 10),
    ] {
        if bytes >= size {
            let whole = bytes / size;
            let tenth = (bytes % size) * 10 / size;
            return if tenth == 0 {
                format!("{whole} {unit}")
            } else {
                format!("{whole}.{tenth} {unit}")
            };
        }
    }
    format!("{bytes} B")
}

fn submit_from(id: &str, size: Option<wrq_core::Size>, out: &mut impl Write) -> Result<u8> {
    let mut request = Request::new("submit-from");
    request.id = Some(id.to_owned());
    request.replacement_size = size;
    request.worktree = Some(source::identify(&std::env::current_dir()?)?.1.worktree);
    transport::call(&request)?;
    writeln!(out, "{id}")?;
    Ok(0)
}

struct PreparedSubmission {
    submission: Submission,
    receipt: Option<(String, String)>,
}

pub(crate) fn check_expected_source_sha256(
    raw: Option<&str>,
    actual: &str,
) -> Result<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let expected = wrq_coordinator::normalize_sha256_digest(raw)?;
    anyhow::ensure!(
        actual == expected,
        "source tree digest mismatch: expected {expected}, got {actual}"
    );
    Ok(Some(expected))
}

fn prepare(args: &JobArgs, foreground: bool) -> Result<Vec<PreparedSubmission>> {
    let name = args.name.as_deref().context("missing job name")?;
    let cwd = std::env::current_dir()?;
    let (root, mut source) = source::identify(&cwd)?;
    let owner = config::effective()?.owner.value;
    source.owner = (!owner.is_empty()).then_some(owner);
    let path = args
        .file
        .clone()
        .or_else(|| wrq_core::find_job_file(&cwd, &root, std::path::Path::is_file))
        .context("no .wrq.toml found up to the git root; use -f FILE")?;
    let text = fs::read_to_string(&path)?;
    let file = wrq_core::JobFile::parse(&text)?;
    let kind = file.kind(name)?;
    let legacy_text = wrq_core::JobFile::legacy_text(&text)?;
    let selected = if kind == wrq_core::Kind::Tla || !args.config.is_empty() {
        let dir = fs::canonicalize(&path)?;
        Some(crate::tla_select::select_configurations(
            &file,
            name,
            &args.config,
            dir.parent().context("job file has no parent")?,
            &root,
        )?)
    } else {
        None
    };
    if kind != wrq_core::Kind::Container {
        anyhow::ensure!(
            args.expect_source_sha256.is_none(),
            "--expect-source-sha256 applies only to container jobs"
        );
        return crate::tla::prepare(
            args,
            foreground,
            &path,
            &legacy_text,
            &file,
            &source,
            selected.as_deref(),
        )
        .map(|list| {
            list.into_iter()
                .map(|submission| PreparedSubmission {
                    submission,
                    receipt: None,
                })
                .collect()
        });
    }
    anyhow::ensure!(args.size.is_none(), "--size applies only to TLA jobs");
    let pkg = source::package(
        &root,
        transport::number("WRQ_ARCHIVE_CAP", 64 * 1024 * 1024)?,
    )?;
    let expect_source_sha256 = check_expected_source_sha256(
        args.expect_source_sha256.as_deref(),
        &pkg.source_tree_sha256,
    )?;
    Ok(vec![PreparedSubmission {
        submission: Submission {
            id: uuid::Uuid::new_v4().simple().to_string(),
            source,
            job_file: legacy_text.into_owned(),
            rerun_on_loss: file.rerun_on_loss(name)?,
            critical: args.critical,
            no_cache: args.no_cache,
            name: name.to_owned(),
            args: args.args.clone(),
            archive: pkg.archive,
            lease: foreground.then(|| uuid::Uuid::new_v4().simple().to_string()),
            lease_window_ms: None,
            tla: None,
            expect_source_sha256,
        },
        receipt: Some((pkg.archive_sha256, pkg.source_tree_sha256)),
    }])
}

/// The service that runs a job's command when the job starts sidecars; none for a job without.
pub(crate) fn main_service(job: &wrq_coordinator::Job) -> Option<String> {
    if let Some(service) = &job.main_service {
        return (!service.is_empty()).then(|| service.clone());
    }
    let file = wrq_core::JobFile::parse_saved(&job.job_file).ok()?;
    let container = file.job(&job.name).ok()?;
    (!container.sidecars.is_empty()).then(|| container.service.clone())
}

/// Print output records on the stream they came from, leaving out the lines of every service but
/// `main` when it is given. A marker is wrq's own, not a service's, and always prints.
pub(crate) fn replay(
    logs: Vec<LogLine>,
    main: Option<&str>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<()> {
    let mut stderr_unterminated = false;
    for line in logs {
        let build = line.service == "build:";
        if !build && line.stream != Stream::Marker && main.is_some_and(|main| main != line.service)
        {
            continue;
        }
        let target: &mut dyn Write = if line.stream == Stream::Stdout {
            out
        } else {
            err
        };
        if build {
            write!(target, "build: ")?;
        }
        write!(target, "{}", line.text)?;
        if line.newline || build {
            writeln!(target)?;
        }
        if line.stream != Stream::Stdout {
            stderr_unterminated = !line.newline && !build;
        }
    }
    if stderr_unterminated {
        writeln!(err)?;
    }
    Ok(())
}

pub(crate) fn wait_request(
    id: &str,
    lease: Option<String>,
    directory: &std::path::Path,
) -> Result<Request> {
    let mut request = Request::new("wait");
    request.id = Some(id.into());
    request.build_feed = lease.is_none();
    if lease.is_some() {
        request.worktree = Some(source::identify(directory)?.1.worktree);
    }
    request.lease = lease;
    Ok(request)
}

pub(crate) fn http_wait_allowed(url: &str) -> bool {
    !url.is_empty()
}

#[derive(Debug)]
pub(crate) struct LeaseFailure(pub(crate) anyhow::Error);
impl std::fmt::Display for LeaseFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}
impl std::error::Error for LeaseFailure {}

pub(crate) struct FirstReplay {
    pub(crate) first: Option<Result<crate::follow::Chunk>>,
    pub(crate) client: crate::follow::HttpReplay,
    pub(crate) lease: Option<crate::lease::LeaseGuard>,
}

impl crate::follow::ReplayClient for FirstReplay {
    fn replay(&mut self, id: &str, cursor: crate::follow::Cursor) -> Result<crate::follow::Chunk> {
        if let Some(lease) = &self.lease {
            lease.check().map_err(LeaseFailure)?;
        }
        self.first
            .take()
            .unwrap_or_else(|| self.client.replay(id, cursor))
    }

    fn attempt(&self) -> (Option<u64>, bool) {
        self.client.attempt()
    }

    fn progress(&mut self, id: &str) -> Result<Option<String>> {
        if let Some(lease) = &self.lease {
            lease.check().map_err(LeaseFailure)?;
        }
        let job = http_job_once(id, &self.client.base, &self.client.transport)?;
        if job.phase != wrq_runner::Phase::Queued {
            return Ok(None);
        }
        Ok(Some(
            job.progress
                .clone()
                .unwrap_or_default()
                .line(&job, now_ms()),
        ))
    }
}

fn http_job(id: &str, http: &crate::http_transport::UreqTransport) -> Result<wrq_coordinator::Job> {
    http_job_with(id, |request| {
        transport::call_with_transport(request, Some(http))
    })
}

fn http_job_once(
    id: &str,
    base: &str,
    http: &crate::http_transport::UreqTransport,
) -> Result<wrq_coordinator::Job> {
    http_job_with(id, |request| {
        let reply = if request.verb == "status" {
            let seconds = transport::request_call_seconds(request, false)?;
            crate::http_reads::read(base, request, Duration::from_secs(seconds), false)?
        } else {
            crate::http_reads::read_with_transport(base, request, http, false)?
        };
        reply.context("HTTP progress request unavailable")
    })
}

pub(crate) fn http_job_with(
    id: &str,
    mut call: impl FnMut(&Request) -> Result<wrq_coordinator::Response>,
) -> Result<wrq_coordinator::Job> {
    let mut listing = Request::new("ls");
    listing.id = Some(id.to_owned());
    let listed = call(&listing)?;
    let job = listed
        .jobs
        .iter()
        .find(|job| job.id == id)
        .context("coordinator did not return the waited job")?;
    if job.main_service.is_some() {
        return Ok(job.clone());
    }
    let mut status = Request::new("status");
    status.worktree = Some(job.source.worktree.clone());
    let details = call(&status)?;
    if details.truncated {
        eprintln!("wrq: status: level series omitted; use the job page for full progress");
    }
    details
        .jobs
        .into_iter()
        .find(|job| job.id == id)
        .context("coordinator did not return the waited job")
}

fn replay_job(client: &crate::follow::HttpReplay) -> Option<wrq_coordinator::Job> {
    let value = serde_json::to_value(&client.wait_job.as_ref()?.job).ok()?;
    serde_json::from_value(value).ok()
}

fn replay_main_service(
    sidecars: bool,
    client: &crate::follow::HttpReplay,
    replay_has_job: bool,
    job: Option<&wrq_coordinator::Job>,
) -> Option<String> {
    if sidecars {
        None
    } else if replay_has_job {
        client
            .wait_job
            .as_ref()
            .and_then(|info| info.main_service.clone())
    } else {
        job.and_then(main_service)
    }
}

#[cfg(test)]
pub(crate) fn http_wait(
    base: &str,
    id: &str,
    sidecars: bool,
    out: &mut impl Write,
    err: &mut impl Write,
    stop: &AtomicBool,
) -> Result<Option<u8>> {
    http_wait_with_lease(base, id, sidecars, out, err, stop, None)
}

#[cfg(test)]
pub(crate) fn http_wait_with_lease(
    base: &str,
    id: &str,
    sidecars: bool,
    out: &mut impl Write,
    err: &mut impl Write,
    stop: &AtomicBool,
    request: Option<&Request>,
) -> Result<Option<u8>> {
    http_wait_with_lease_inner(base, id, sidecars, out, err, stop, request, None)
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal HTTP follow entry threading optional captured job slot"
)]
fn http_wait_with_lease_inner(
    base: &str,
    id: &str,
    sidecars: bool,
    out: &mut impl Write,
    err: &mut impl Write,
    stop: &AtomicBool,
    request: Option<&Request>,
    captured_job: Option<&mut Option<wrq_coordinator::Job>>,
) -> Result<Option<u8>> {
    use crate::follow::{Cursor, HttpReplay, ReplayClient};
    let foreground = request.filter(|request| request.lease.is_some());
    let verdict_only = request.is_some_and(|request| request.verdict_only);
    if stop.load(Ordering::Relaxed) {
        return Ok(Some(interrupted(id, foreground.is_some())));
    }
    let mut client = HttpReplay::new(
        base.to_owned(),
        Duration::from_secs(transport::call_seconds()?),
    );
    client.transport = client.transport.with_build_feed(foreground.is_none());
    client.transport.set_verdict_only(verdict_only);
    let cursor = Cursor { seq: 0, offset: 0 };
    // Once replay has returned output, switching to exec would lose the byte offset and replay it.
    let initial = client.replay(id, cursor);
    client.transport.set_verdict_only(false);
    let first = match initial {
        Ok(chunk) => Ok(chunk),
        Err(error) if error.is::<transport::ConnectionFault>() => return Ok(None),
        Err(error) if error.is::<transport::HttpFault>() => Err(error),
        Err(error) => return Err(error),
    };
    let lease = match foreground {
        Some(request) if !first.as_ref().is_ok_and(|chunk| chunk.ended) => {
            Some(crate::lease::LeaseGuard::start_with_transport(
                base.into(),
                id.into(),
                request
                    .worktree
                    .clone()
                    .context("missing foreground worktree")?,
                request.lease.clone().context("missing foreground lease")?,
                Duration::from_millis(transport::number("WRQ_POLL_MS", 500)?),
                client.transport.clone(),
                Duration::from_secs(transport::number(
                    "WRQ_RECONNECT_SECS",
                    transport::RECONNECT_SECONDS,
                )?),
            ))
        }
        _ => None,
    };
    let initial_job = replay_job(&client);
    let replay_has_job = initial_job.is_some();
    let job = if sidecars || replay_has_job {
        initial_job
    } else {
        Some(http_job(id, &client.transport)?)
    };
    let main = replay_main_service(sidecars, &client, replay_has_job, job.as_ref());
    let finished_job =
        job.filter(|job| job.outcome.is_some() && first.as_ref().is_ok_and(|chunk| chunk.ended));
    let mut client = FirstReplay {
        first: Some(first),
        client,
        lease,
    };
    let result = crate::follow::follow_job(
        &mut client,
        id,
        cursor,
        main.as_deref(),
        out,
        err,
        stop,
        Duration::from_millis(transport::number("WRQ_POLL_MS", 500)?),
        &mut |duration| crate::follow::sleep_interruptibly(duration, stop, &mut std::thread::sleep),
    );
    if result.is_err() && stop.load(Ordering::Relaxed) {
        return Ok(Some(interrupted(id, foreground.is_some())));
    }
    client
        .lease
        .take()
        .map(crate::lease::LeaseGuard::finish)
        .transpose()?;
    finish_http_follow(result, id, finished_job, &client.client, err, captured_job)
}

fn finish_http_follow(
    result: Result<i32>,
    id: &str,
    finished_job: Option<wrq_coordinator::Job>,
    client: &crate::follow::HttpReplay,
    err: &mut impl Write,
    captured_job: Option<&mut Option<wrq_coordinator::Job>>,
) -> Result<Option<u8>> {
    match result {
        Ok(code) => {
            let job = finished_job
                .or_else(|| replay_job(client))
                // Optional details must not restart the reconnect timer after the job ended.
                .or_else(|| http_job_once(id, &client.base, &client.transport).ok());
            if let Some(job) = &job {
                crate::http_transport::record_job_timing(job.submitted_ms, job.ended_ms);
            }
            if let Some(slot) = captured_job {
                *slot = job.clone();
            }
            match job.and_then(|job| job.outcome.clone().map(|outcome| (job, outcome))) {
                Some((job, outcome)) => {
                    writeln!(err, "wrq: job {id} {}", job_explanation(&job, &outcome))?;
                }
                None => writeln!(err, "wrq: job {id}: outcome unavailable")?,
            }
            Ok(Some(u8::try_from(code).unwrap_or(70)))
        }
        Err(error) => match error.downcast::<LeaseFailure>() {
            Ok(failure) => Err(failure.0),
            Err(error) => Err(error),
        },
    }
}

fn wait_command(
    id: &str,
    replay: bool,
    sidecars: bool,
    summary: bool,
    json: bool,
    out: &mut impl Write,
    stop: &AtomicBool,
) -> Result<u8> {
    let mut request = wait_request(id, None, &std::env::current_dir()?)?;
    if !summary {
        request.verdict_only = !replay;
        return wait_with_request(id, sidecars, out, &mut std::io::stderr(), stop, request);
    }
    request.verdict_only = false;
    let mut captured = Vec::new();
    let mut captured_err = Vec::new();
    let mut captured_job = None;
    let code = wait_with_request_inner(
        id,
        sidecars,
        &mut captured,
        &mut captured_err,
        stop,
        request,
        Some(&mut captured_job),
    )?;
    if stop.load(Ordering::Relaxed) {
        return Ok(code);
    }
    let log_text = String::from_utf8_lossy(&captured);
    let summary_val = build_tla_summary(id, captured_job.as_ref(), i32::from(code), &log_text);
    if json {
        serde_json::to_writer(&mut *out, &summary_val)?;
        writeln!(out)?;
    } else {
        write!(out, "{}", wrq_runner::format_tla_summary_text(&summary_val))?;
    }
    Ok(code)
}

fn resolve_check_source(spec: &Path, cwd: &Path) -> Result<wrq_coordinator::Source> {
    let spec_dir = spec
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(cwd);
    let mut source = source::identify(cwd)
        .or_else(|_| source::identify(spec_dir))
        .map(|(_, s)| s)
        .unwrap_or_else(|_| {
            let canonical =
                std::fs::canonicalize(spec_dir).unwrap_or_else(|_| spec_dir.to_path_buf());
            let project = canonical
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                .unwrap_or("tla")
                .to_owned();
            wrq_coordinator::Source {
                project,
                worktree: canonical.display().to_string(),
                agent: std::env::var("WRQ_AGENT").ok(),
                branch: None,
                repository: None,
                owner: None,
            }
        });
    let owner = config::effective()?.owner.value;
    source.owner = (!owner.is_empty()).then_some(owner);
    Ok(source)
}

fn tla_check_command(
    args: &crate::cli::TlaCheckArgs,
    out: &mut impl Write,
    stop: &AtomicBool,
) -> Result<u8> {
    let cwd = std::env::current_dir()?;
    let source = resolve_check_source(&args.spec, &cwd)?;
    let submission = crate::tla::prepare_check(args, &source)?;
    let id = submission.id.clone();
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    transport::call(&request)?;
    if args.wait || args.summary {
        return wait_command(&id, false, false, args.summary, args.json, out, stop);
    }
    writeln!(out, "{id}")?;
    Ok(0)
}

fn tla_trace_command(id: &str, json: bool, out: &mut impl Write, stop: &AtomicBool) -> Result<u8> {
    let mut request = wait_request(id, None, &std::env::current_dir()?)?;
    request.verdict_only = false;
    let mut captured = Vec::new();
    let mut captured_err = Vec::new();
    let code = wait_with_request_inner(
        id,
        false,
        &mut captured,
        &mut captured_err,
        stop,
        request,
        None,
    )?;
    if stop.load(Ordering::Relaxed) {
        return Ok(code);
    }
    let trace = wrq_runner::parse_tla_trace(&String::from_utf8_lossy(&captured));
    if json {
        serde_json::to_writer(&mut *out, &trace)?;
        writeln!(out)?;
    } else {
        write!(out, "{}", wrq_runner::format_tla_trace_text(&trace))?;
    }
    Ok(0)
}

pub(crate) fn build_tla_summary(
    id: &str,
    job: Option<&wrq_coordinator::Job>,
    exit_code: i32,
    log: &str,
) -> wrq_runner::TlaSummary {
    let parsed_facts = wrq_runner::summarize_tla_log(log);
    let stored_facts = job
        .and_then(|j| j.attempt.as_ref())
        .and_then(|a| a.facts.as_ref());
    let errors = stored_facts
        .map(|f| f.tla.errors.as_slice())
        .filter(|e| !e.is_empty())
        .unwrap_or(&parsed_facts.errors);
    let counts = stored_facts
        .and_then(|f| f.tla.counts)
        .or(parsed_facts.counts)
        .map(|c| {
            wrq_runner::TlaSummaryCounts::from_counts(
                c,
                wrq_runner::detect_optimization_reduced(log),
            )
        });
    let violation = wrq_runner::parse_tla_violation(errors);
    let parse_error = wrq_runner::parse_tla_parse_error(errors);
    let trace = wrq_runner::parse_tla_trace(log);
    let engine = job
        .and_then(|j| j.tla.as_ref())
        .and_then(|t| t.identity.split_whitespace().next())
        .map(str::to_owned);
    let outcome = job
        .and_then(|j| j.outcome.as_ref())
        .map_or_else(|| fallback_outcome_label(exit_code), outcome_kind_label);
    let running_ms = job.map_or(0, |j| {
        let attempt_ms = stored_facts.map_or_else(
            || {
                j.attempt.as_ref().map_or(0, |a| {
                    a.ended_ms
                        .unwrap_or(a.started_ms)
                        .saturating_sub(a.started_ms)
                })
            },
            |f| f.elapsed_ms,
        );
        j.prior_running_ms.saturating_add(attempt_ms)
    });
    wrq_runner::TlaSummary {
        id: id.to_owned(),
        engine,
        outcome,
        exit_code,
        violation_type: violation.as_ref().map(|v| v.kind.clone()),
        violation_name: violation.and_then(|v| v.name),
        parse_error,
        counts,
        running_ms,
        trace_length: trace.states.len(),
        actions: trace.actions,
        lasso: trace.lasso,
    }
}

fn fallback_outcome_label(exit_code: i32) -> String {
    match exit_code {
        0 => "passed",
        70 => "error",
        75 => "paused",
        124 => "timeout",
        130 => "cancelled",
        137 => "oom",
        _ => "failed",
    }
    .to_owned()
}

fn outcome_kind_label(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Passed => "passed",
        Outcome::Unexpected => "unexpected",
        Outcome::Failed(_) => "failed",
        Outcome::Oom => "oom",
        Outcome::Timeout => "timeout",
        Outcome::Cancelled => "cancelled",
        Outcome::Paused(_) => "paused",
        Outcome::Error(_) => "error",
    }
    .to_owned()
}

pub(crate) fn wait(
    id: &str,
    lease: Option<String>,
    sidecars: bool,
    out: &mut impl Write,
    stop: &AtomicBool,
) -> Result<u8> {
    wait_with_err(id, lease, sidecars, out, &mut std::io::stderr(), stop)
}

pub(crate) fn wait_with_err(
    id: &str,
    lease: Option<String>,
    sidecars: bool,
    out: &mut impl Write,
    err: &mut impl Write,
    stop: &AtomicBool,
) -> Result<u8> {
    let request = wait_request(id, lease, &std::env::current_dir()?)?;
    wait_with_request(id, sidecars, out, err, stop, request)
}

fn wait_with_request(
    id: &str,
    sidecars: bool,
    out: &mut impl Write,
    err: &mut impl Write,
    stop: &AtomicBool,
    request: Request,
) -> Result<u8> {
    wait_with_request_inner(id, sidecars, out, err, stop, request, None)
}

fn wait_with_request_inner(
    id: &str,
    sidecars: bool,
    out: &mut impl Write,
    err: &mut impl Write,
    stop: &AtomicBool,
    mut request: Request,
    mut captured_job: Option<&mut Option<wrq_coordinator::Job>>,
) -> Result<u8> {
    crate::http_transport::begin_job_timing();
    let settings = config::effective()?;
    if http_wait_allowed(&settings.url.value) {
        if let Some(code) = http_wait_with_lease_inner(
            &settings.url.value,
            id,
            sidecars,
            out,
            err,
            stop,
            Some(&request),
            captured_job.as_deref_mut(),
        )? {
            return Ok(code);
        }
    }
    let interval = Duration::from_secs(transport::number("WRQ_PROGRESS_SECS", 10)?);
    let mut progress = None;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(interrupted(id, request.lease.is_some()));
        }
        let reply = match transport::call(&request) {
            Ok(reply) => reply,
            Err(_) if stop.load(Ordering::Relaxed) => {
                return Ok(interrupted(id, request.lease.is_some()))
            }
            Err(error) => return Err(error),
        };
        let main = if sidecars {
            None
        } else {
            reply.jobs.first().and_then(main_service)
        };
        replay(reply.logs, main.as_deref(), out, err)?;
        out.flush()?;
        request.after = reply.cursor;
        request.verdict_only = false;
        let job = reply
            .jobs
            .first()
            .context("coordinator did not return the waited job")?;
        if let Some(outcome) = &job.outcome {
            crate::http_transport::record_job_timing(job.submitted_ms, job.ended_ms);
            if let Some(slot) = captured_job {
                *slot = Some(job.clone());
            }
            writeln!(err, "wrq: job {id} {}", job_explanation(job, outcome))?;
            return Ok(u8::try_from(outcome.exit_code()).unwrap_or(70));
        }
        let now = Instant::now();
        if job.phase == wrq_runner::Phase::Queued
            && crate::follow::progress_due(progress, interval, now)
        {
            writeln!(err, "wrq: job {id} {}", reply.progress)?;
            progress = Some(now);
        }
        std::thread::sleep(Duration::from_millis(transport::number(
            "WRQ_POLL_MS",
            500,
        )?));
    }
}

pub(crate) fn job_explanation(job: &wrq_coordinator::Job, outcome: &Outcome) -> String {
    let reading = quota_reason(job).filter(|reason| reason.starts_with("kernel OOM;"));
    let explanation = explain_outcome(
        job,
        outcome,
        quota_reason(job).filter(|_| reading.is_none()),
    );
    if let (Outcome::Oom, Some(reading)) = (outcome, reading) {
        format!("{explanation}; {reading}")
    } else {
        explanation
    }
}

pub(crate) fn explain_outcome(
    job: &wrq_coordinator::Job,
    outcome: &Outcome,
    reason: Option<&str>,
) -> String {
    if let (Outcome::Oom, Some(reason)) = (outcome, reason) {
        let cap = job
            .progress
            .as_ref()
            .and_then(|progress| progress.memory_cap);
        return cap.map_or_else(
            || format!("oom: {reason}"),
            |cap| format!("oom: {reason}; {}", cap.cap_note()),
        );
    }
    let size = match job.size.unwrap_or(wrq_core::Size::Small) {
        wrq_core::Size::Small => Some("medium"),
        wrq_core::Size::Medium => Some("big"),
        wrq_core::Size::Big => None,
    };
    // TLC recovers only with the threads that wrote its checkpoint, so a bigger size is no help.
    let tlc = job.checkpoint_workers;
    let size = size.filter(|_| tlc.is_none());
    let workers = tlc.map_or_else(
        || "it runs one worker per CPU of its size".into(),
        |cpus| format!("it continues with {cpus} workers, the count its TLC checkpoint fixes"),
    );
    match outcome {
        Outcome::Paused(pause) => job.pause_next_steps(pause).join("\n  "),
        Outcome::Oom if job.tla.is_some() => {
            let options = size.map_or_else(
                || "--memory <higher>".into(),
                |size| format!("--size {size}"),
            );
            if job.checkpoint.is_some() {
                format!(
                    "oom: killed at its memory limit; resume with wrq tla resume {} {options}; {workers}",
                    job.id
                )
            } else {
                format!("oom: killed at its memory limit; no kept checkpoint; resubmit with wrq submit {} {options}", job.name)
            }
        }
        Outcome::Passed => "passed (exit 0)".into(),
        Outcome::Unexpected => {
            let expected = match &job.expectation {
                Some(wrq_core::Expectation::Pass) => "all properties to pass".into(),
                Some(wrq_core::Expectation::Fail(name)) => format!("{name} to be violated"),
                None => return "unexpected result (exit 1)".into(),
            };
            let observed = job
                .attempt
                .as_ref()
                .and_then(|attempt| attempt.facts.as_ref())
                .map_or_else(
                    || "checker result unavailable".into(),
                    |facts| {
                        facts
                            .tla
                            .errors
                            .first()
                            .and_then(|line| line.lines().next())
                            .map_or_else(
                                || {
                                    if facts.exit_status == Some(0) {
                                        "checker passed".into()
                                    } else {
                                        "checker reported a different result".into()
                                    }
                                },
                                str::to_owned,
                            )
                    },
                );
            format!("unexpected result: expected {expected}; {observed} (exit 1)")
        }
        Outcome::Failed(wrq_runner::TLA_PARSE_ERROR_EXIT) if job.tla.is_some() => {
            "parse or semantic error (exit 65)".into()
        }
        Outcome::Failed(code) => {
            let near_unfreeze = job
                .ended_ms
                .zip(
                    job.attempt
                        .as_ref()
                        .and_then(|a| a.overload_freeze.as_ref()),
                )
                .is_some_and(|(ended, freeze)| freeze.recently_unfrozen(ended));
            let note = if near_unfreeze {
                "; within a minute of an overload unfreeze"
            } else {
                ""
            };
            format!("failed (exit {code}){note}")
        }
        Outcome::Oom => job
            .progress
            .as_ref()
            .and_then(|progress| progress.memory_cap)
            .map_or_else(
                || "oom: killed at its memory limit; resubmit with a higher limit".into(),
                |cap| format!("oom: {}", cap.oom_reason()),
            ),
        Outcome::Timeout => "timeout: reached its time cap".into(),
        Outcome::Cancelled => "cancelled".into(),
        Outcome::Error(reason) => format!("error: {reason}"),
    }
}

/// Why the job's containers together passed its memory quota, when that ended it.
fn quota_reason(job: &wrq_coordinator::Job) -> Option<&str> {
    job.attempt.as_ref()?.oom_reason.as_deref()
}

fn interrupted(id: &str, foreground: bool) -> u8 {
    if foreground {
        let mut cancel = Request::new("cancel");
        cancel.id = Some(id.into());
        let result = std::env::current_dir()
            .map_err(Into::into)
            .and_then(|dir| source::identify(&dir))
            .and_then(|(_, source)| {
                cancel.worktree = Some(source.worktree);
                transport::call(&cancel)
            });
        if let Err(error) = result {
            eprintln!("wrq: job {id}: cancellation could not be delivered: {error}; the foreground lease will expire");
        }
    }
    eprintln!("wrq: job {id}: client interrupted");
    130
}
