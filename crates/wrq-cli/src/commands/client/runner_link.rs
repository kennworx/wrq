//! Runner host identity and manager connection options.
//! Resolves flags, environment and credential files before starting a service.

use super::{fs, Context, Path, Result};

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
) -> Result<(wrq_core::Pool, Option<wrq_manager::QuicPoolOptions>)> {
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
    Option<wrq_manager::QuicPoolOptions>,
    Option<wrq_manager::PeerRuntimeConfig>,
)> {
    let listen_addr = resolve_socket_addr(listen_runners, "WRQ_LISTEN_RUNNERS")?;
    let (loaded_pool, iroh_pool, peer_cfg) = match pool {
        Some(path) => {
            let configured = wrq_manager::load_configured_pool(path)?;
            let needs_iroh =
                !configured.host_identities.is_empty() || !configured.elastic_groups.is_empty();
            let has_peers = !configured.peers.is_empty();
            anyhow::ensure!(
                !(needs_iroh && has_peers),
                "pool cannot combine iroh runner hosts/[[elastic]] with [[peers]] on one [mgr] identity yet"
            );
            let secret_key = wrq_manager::load_mgr_secret_key(path, false)?;
            let peer_cfg = if has_peers {
                let key = secret_key
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("[[peers]] requires a [mgr] section"))?;
                Some(wrq_manager::PeerRuntimeConfig::from_configured_pool(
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
                        wrq_manager::EnrollmentAuthority::new(
                            configured.elastic_groups,
                            static_hosts,
                            std::sync::Arc::new(wrq_manager::GceJwtVerifier::new()),
                            initial,
                            audience,
                        )
                        .with_spill_order(configured.spill_order),
                    ))
                };
                wrq_manager::IrohPoolOptions {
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
        Some(wrq_manager::QuicPoolOptions {
            listen_addr,
            iroh: iroh_pool,
            auth_token,
        })
    } else {
        None
    };
    Ok((loaded_pool, quic, peer_cfg))
}

fn load_persisted_enrolled_hosts(root: &Path) -> wrq_manager::EnrolledHosts {
    use wrq_manager::Store as _;
    let db = root.join("state.sqlite");
    if !db.is_file() {
        return wrq_manager::EnrolledHosts::default();
    }
    wrq_manager::SqliteStore::open(&db)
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
) -> Result<Option<wrq_manager::QuicRunnerOptions>> {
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
    Ok(Some(wrq_manager::QuicRunnerOptions {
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
) -> Result<wrq_manager::QuicRunnerOptions> {
    let auth_token = resolve_quic_auth_token(
        auth_token_file,
        auth_token_openbao,
        auth_token,
        "--manager-iroh",
    )?;
    let manager_id: wrq_manager::IrohEndpointId = raw_id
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
    let secret_key = wrq_manager::load_runner_secret_key(&key_path, true)?;
    eprintln!("wrq: runner iroh endpoint identity {}", secret_key.public());
    let relay_raw = iroh_relay
        .map(str::to_owned)
        .or_else(|| std::env::var("WRQ_IROH_RELAY").ok())
        .unwrap_or_else(|| "default".to_owned());
    let relay = wrq_manager::IrohRelayConfig::parse(&relay_raw)?;
    let enrollment_credential = read_enrollment_credential(enrollment_credential_file)?;
    Ok(wrq_manager::QuicRunnerOptions {
        manager_addr: None,
        iroh: Some(wrq_manager::IrohRunnerOptions {
            manager_addr: wrq_manager::IrohEndpointAddr::from(manager_id),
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
        return wrq_manager::fetch_kv2_from_env(spec);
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
