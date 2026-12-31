//! Manager ↔ runner transport over iroh QUIC on ALPN `wrq/runner/1`.
//!
//! Authenticates remote and cloud runners by their stable iroh endpoint identity
//! plus the shared runner auth token before decoding any runner RPC, reusing the
//! same length-prefixed postcard framing as `runner_quic`.

use crate::{
    pool_config::IrohRelayConfig,
    runner_events::{
        ManagerTelemetryAckV1, RunnerEventLog, RunnerTelemetryBatchV1, SequencedTelemetryV1,
    },
    runner_quic::{
        dispatch_manager_msg, record_telemetry_batch, register_runner_connection, ConnectedRunner,
        Hello, ManagerMsg, PeerEntry, RunnerConnection, Welcome, ALPN, CAP_EXEC_V1,
        CAP_TELEMETRY_V1, MAX_FRAME_BYTES, PROTOCOL_VERSION,
    },
};
use anyhow::{bail, ensure, Context, Result};
use iroh::{endpoint::presets, Endpoint, EndpointAddr, RelayMap, RelayMode};
use iroh_base::{EndpointId, SecretKey};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
    time::Duration,
};
use subtle::ConstantTimeEq;

/// Outbound iroh client run by a remote or cloud runner to connect to a coordinator hub.
pub struct IrohRunnerClient {
    endpoint: Endpoint,
    connection: iroh::endpoint::Connection,
    runtime: tokio::runtime::Handle,
}

impl IrohRunnerClient {
    /// Connect to a coordinator's iroh endpoint on ALPN `wrq/runner/1`, complete the
    /// [`Hello`] → [`Welcome`] handshake, and return the active client and manager [`Welcome`].
    pub async fn connect(
        secret_key: SecretKey,
        relay: IrohRelayConfig,
        manager_addr: impl Into<EndpointAddr>,
        hello: Hello,
    ) -> Result<(Self, Welcome)> {
        let target = apply_custom_relay(manager_addr.into(), &relay);
        let endpoint = bind_iroh_endpoint(secret_key, relay, false).await?;
        let manager_id = target.id;
        let connection = endpoint
            .connect(target, ALPN)
            .await
            .with_context(|| format!("connect iroh runner client to {manager_id}"))?;
        let (mut send, mut recv) = connection.open_bi().await?;
        write_iroh_frame(&mut send, &hello).await?;
        send.finish()?;
        let welcome: Welcome = read_iroh_frame(&mut recv).await?;
        ensure!(
            welcome.protocol_version == PROTOCOL_VERSION,
            "unsupported manager protocol version {}",
            welcome.protocol_version
        );
        Ok((
            Self {
                endpoint,
                connection,
                runtime: tokio::runtime::Handle::current(),
            },
            welcome,
        ))
    }

    /// Serve incoming manager commands until the connection closes or `stop` is set.
    pub async fn serve_loop<F>(&self, handler: Arc<F>, stop: Arc<AtomicBool>) -> Result<()>
    where
        F: Fn(Vec<u8>) -> Result<Vec<u8>> + Send + Sync + 'static,
    {
        while !stop.load(Ordering::Relaxed) {
            let stream = tokio::select! {
                incoming = self.connection.accept_bi() => incoming,
                () = tokio::time::sleep(Duration::from_millis(100)) => continue,
            };
            let (mut send, mut recv) = match stream {
                Ok(pair) => pair,
                Err(_) if stop.load(Ordering::Relaxed) => break,
                Err(error) => return Err(error.into()),
            };
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let frame = read_iroh_frame::<ManagerMsg>(&mut recv).await;
                let reply = dispatch_manager_msg(frame, handler).await;
                if write_iroh_frame(&mut send, &reply).await.is_ok() {
                    let _ = send.finish();
                }
            });
        }
        Ok(())
    }

    /// Push a batch of sequenced telemetry events to the coordinator and return its ack `seq`.
    pub async fn push_telemetry(&self, events: Vec<SequencedTelemetryV1>) -> Result<u64> {
        let (mut send, mut recv) = self.connection.open_bi().await?;
        write_iroh_frame(&mut send, &RunnerTelemetryBatchV1 { events }).await?;
        send.finish()?;
        let ack: ManagerTelemetryAckV1 = read_iroh_frame(&mut recv).await?;
        Ok(ack.ack_seq)
    }

    /// Replay buffered events with `seq > after_seq` from `log` and prune acknowledged rows.
    pub async fn replay_and_ack(&self, log: &mut RunnerEventLog, after_seq: u64) -> Result<u64> {
        let pending = log.after(after_seq, 512)?;
        if pending.is_empty() {
            return Ok(after_seq);
        }
        let ack = self.push_telemetry(pending).await?;
        if ack > 0 {
            log.acknowledge(ack)?;
        }
        Ok(ack)
    }

    /// Close the connection and underlying iroh endpoint cleanly.
    pub fn close(&self) {
        self.connection.close(0u32.into(), b"runner shutdown");
        let endpoint = self.endpoint.clone();
        self.runtime.spawn(async move {
            endpoint.close().await;
        });
    }
}

pub(crate) fn apply_custom_relay(target: EndpointAddr, relay: &IrohRelayConfig) -> EndpointAddr {
    if let IrohRelayConfig::Custom(url) = relay {
        if target.relay_urls().next().is_none() {
            return target.with_relay_url(url.clone());
        }
    }
    target
}

pub(crate) fn custom_relay_map(url: iroh_base::RelayUrl, token: Option<&str>) -> RelayMap {
    let map = RelayMap::from_iter([url]);
    match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => map.with_auth_token(t.to_owned()),
        None => map,
    }
}

pub(crate) fn build_iroh_endpoint_with_alpns(
    secret_key: SecretKey,
    relay: IrohRelayConfig,
    alpns: &[&[u8]],
) -> iroh::endpoint::Builder {
    let builder = match relay {
        IrohRelayConfig::Default => Endpoint::builder(presets::N0).relay_mode(RelayMode::Default),
        IrohRelayConfig::Custom(url) => {
            let token = std::env::var("WRQ_IROH_RELAY_TOKEN").ok();
            let map = custom_relay_map(url, token.as_deref());
            Endpoint::builder(presets::N0).relay_mode(RelayMode::Custom(map))
        }
        IrohRelayConfig::Disabled => {
            Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
        }
    };
    let builder = builder.secret_key(secret_key);
    if alpns.is_empty() {
        builder
    } else {
        builder.alpns(alpns.iter().map(|proto| proto.to_vec()).collect())
    }
}

pub(crate) fn build_iroh_endpoint(
    secret_key: SecretKey,
    relay: IrohRelayConfig,
    accept_runner_alpn: bool,
) -> iroh::endpoint::Builder {
    let alpns: &[&[u8]] = if accept_runner_alpn { &[ALPN] } else { &[] };
    build_iroh_endpoint_with_alpns(secret_key, relay, alpns)
}

pub(crate) async fn bind_iroh_endpoint(
    secret_key: SecretKey,
    relay: IrohRelayConfig,
    accept_runner_alpn: bool,
) -> Result<Endpoint> {
    build_iroh_endpoint(secret_key, relay, accept_runner_alpn)
        .bind()
        .await
        .context("bind iroh runner endpoint")
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors accept_runner shared hub state handles"
)]
pub(crate) async fn accept_iroh_runner(
    incoming: iroh::endpoint::Incoming,
    allowed_identities: Arc<RwLock<BTreeMap<EndpointId, String>>>,
    enrollment: Option<Arc<crate::enrollment::EnrollmentAuthority>>,
    peers: Arc<RwLock<BTreeMap<String, PeerEntry>>>,
    ack_seqs: Arc<RwLock<BTreeMap<String, u64>>>,
    telemetry_inbox: Arc<Mutex<VecDeque<(String, SequencedTelemetryV1)>>>,
    registration_epoch: Arc<AtomicU64>,
    manager_id: &str,
    auth_token: &str,
) -> Result<()> {
    let connection = incoming.await?;
    let remote_id = connection.remote_id();
    let known_host = {
        let guard = allowed_identities
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&remote_id).cloned()
    };
    let mode = match (known_host, enrollment.as_ref()) {
        (Some(expected_host), auth) => IrohPeerMode::Known(expected_host, auth),
        (None, Some(auth)) => IrohPeerMode::Enroll(auth),
        (None, None) => {
            connection.close(1u32.into(), b"unknown runner identity");
            bail!("iroh runner `{remote_id}` is not in configured host identities");
        }
    };

    let (mut send, mut recv) = connection.accept_bi().await?;
    let hello: Hello = read_iroh_frame(&mut recv).await?;
    if hello.protocol_version != PROTOCOL_VERSION {
        connection.close(1u32.into(), b"unsupported protocol version");
        bail!(
            "runner `{}` offered unsupported protocol version {}; manager requires {PROTOCOL_VERSION}",
            hello.host,
            hello.protocol_version
        );
    }
    if !bool::from(hello.auth_token.as_bytes().ct_eq(auth_token.as_bytes())) {
        connection.close(1u32.into(), b"unauthorized");
        bail!("iroh runner `{}` failed authentication", hello.host);
    }

    let (host_name, host_config, platform, kinds) =
        resolve_iroh_identity(&connection, remote_id, mode, &allowed_identities, &hello).await?;

    let prior_ack = {
        let guard = ack_seqs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&host_name).copied().unwrap_or(0)
    };
    let negotiated = hello.capabilities & (CAP_EXEC_V1 | CAP_TELEMETRY_V1);
    let welcome = Welcome {
        protocol_version: PROTOCOL_VERSION,
        capabilities: negotiated,
        manager_id: manager_id.to_owned(),
        ack_event_seq: prior_ack,
    };
    write_iroh_frame(&mut send, &welcome).await?;
    send.finish()?;

    let info = ConnectedRunner {
        host: host_name.clone(),
        instance: hello.instance,
        runner_version: hello.runner_version,
        capabilities: negotiated,
        remote_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        host_config,
        platform,
        kinds,
    };
    let telemetry_conn = connection.clone();
    register_runner_connection(
        &peers,
        &registration_epoch,
        RunnerConnection::Iroh(connection),
        info,
    );
    tokio::spawn(receive_iroh_telemetry_loop(
        host_name,
        telemetry_conn,
        ack_seqs,
        telemetry_inbox,
    ));
    Ok(())
}

type ResolvedIdentity = (
    String,
    Option<wrq_core::HostConfig>,
    String,
    Vec<wrq_core::JobKind>,
);

enum IrohPeerMode<'a> {
    Known(
        String,
        Option<&'a Arc<crate::enrollment::EnrollmentAuthority>>,
    ),
    Enroll(&'a Arc<crate::enrollment::EnrollmentAuthority>),
}

async fn resolve_iroh_identity(
    connection: &iroh::endpoint::Connection,
    remote_id: EndpointId,
    mode: IrohPeerMode<'_>,
    allowed_identities: &Arc<RwLock<BTreeMap<EndpointId, String>>>,
    hello: &Hello,
) -> Result<ResolvedIdentity> {
    match mode {
        IrohPeerMode::Known(expected_host, enrollment) => {
            if hello.host != expected_host {
                connection.close(1u32.into(), b"mismatched host");
                bail!(
                    "iroh runner `{remote_id}` claimed host `{}` but is bound to `{expected_host}`",
                    hello.host
                );
            }
            if let Some(enrolled) = enrollment.and_then(|auth| auth.host_record(&expected_host)) {
                if enrolled.effective_phase() == crate::enrollment::ElasticHostPhase::Departed {
                    connection.close(1u32.into(), b"host departed");
                    bail!("enrolled host `{expected_host}` has departed");
                }
                return Ok((
                    enrolled.host,
                    Some(enrolled.host_config),
                    enrolled.platform,
                    enrolled.kinds,
                ));
            }
            let host_config = hello
                .host_config_json
                .as_deref()
                .map(serde_json::from_slice::<wrq_core::HostConfig>)
                .transpose()
                .context("decode runner host_config JSON")?;
            Ok((
                expected_host,
                host_config,
                hello.platform.clone(),
                hello.kinds.clone(),
            ))
        }
        IrohPeerMode::Enroll(authority) => {
            let Some(credential) = hello
                .enrollment_credential
                .as_deref()
                .filter(|c| !c.is_empty())
            else {
                connection.close(1u32.into(), b"unknown runner identity");
                bail!(
                    "iroh runner `{remote_id}` is not enrolled and supplied no enrollment credential"
                );
            };
            let auth = Arc::clone(authority);
            let claimed = hello.host.clone();
            let cred = credential.to_owned();
            let enrolled = match tokio::task::spawn_blocking(move || {
                auth.enroll_connecting_runner(
                    remote_id,
                    &claimed,
                    &cred,
                    crate::enrollment::now_unix_secs(),
                )
            })
            .await
            .map_err(anyhow::Error::from)
            .and_then(|res| res)
            {
                Ok(record) => record,
                Err(error) => {
                    connection.close(1u32.into(), b"enrollment refused");
                    return Err(error);
                }
            };
            {
                let mut guard = allowed_identities
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.insert(remote_id, enrolled.host.clone());
            }
            Ok((
                enrolled.host,
                Some(enrolled.host_config),
                enrolled.platform,
                enrolled.kinds,
            ))
        }
    }
}

async fn receive_iroh_telemetry_loop(
    host: String,
    connection: iroh::endpoint::Connection,
    ack_seqs: Arc<RwLock<BTreeMap<String, u64>>>,
    telemetry_inbox: Arc<Mutex<VecDeque<(String, SequencedTelemetryV1)>>>,
) {
    while let Ok((mut send, mut recv)) = connection.accept_bi().await {
        let Ok(batch) = read_iroh_frame::<RunnerTelemetryBatchV1>(&mut recv).await else {
            break;
        };
        let high = record_telemetry_batch(&host, batch, &ack_seqs, &telemetry_inbox);
        if write_iroh_frame(&mut send, &ManagerTelemetryAckV1 { ack_seq: high })
            .await
            .is_ok()
        {
            let _ = send.finish();
        }
    }
}

pub(crate) async fn write_iroh_frame<T: Serialize>(
    send: &mut iroh::endpoint::SendStream,
    msg: &T,
) -> Result<()> {
    let payload = postcard::to_allocvec(msg).context("encode postcard frame")?;
    ensure!(
        payload.len() <= MAX_FRAME_BYTES,
        "frame exceeds max size ({} > {MAX_FRAME_BYTES})",
        payload.len()
    );
    let len = u32::try_from(payload.len()).context("frame length exceeds u32")?;
    send.write_all(&len.to_be_bytes()).await?;
    send.write_all(&payload).await?;
    Ok(())
}

pub(crate) async fn read_iroh_frame<T: DeserializeOwned>(
    recv: &mut iroh::endpoint::RecvStream,
) -> Result<T> {
    let mut header = [0u8; 4];
    recv.read_exact(&mut header).await?;
    let len =
        usize::try_from(u32::from_be_bytes(header)).context("frame length overflows usize")?;
    ensure!(
        len <= MAX_FRAME_BYTES,
        "incoming frame exceeds max size ({len} > {MAX_FRAME_BYTES})"
    );
    let mut payload = vec![0u8; len];
    recv.read_exact(&mut payload).await?;
    postcard::from_bytes(&payload).context("decode postcard frame")
}
