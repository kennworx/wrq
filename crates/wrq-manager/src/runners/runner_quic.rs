//! Multi-machine manager ↔ runner transport over `noq` QUIC + TLS 1.3 with `postcard` framing.
//!
//! Bidirectional streams use `[u32 BE length][postcard payload]` (max 96 MiB).
//! The optional inventory stream sends one byte per invalidation, without payload.
//! Stream 0 carries the [`Hello`] → [`Welcome`] handshake with protocol version and capability
//! bitflags; subsequent manager-initiated bidirectional streams carry versioned [`ManagerMsg`]
//! instructions and [`RunnerMsg`] replies.

use crate::runner_events::{
    ManagerTelemetryAckV1, RunnerEventLog, RunnerTelemetryBatchV1, SequencedTelemetryV1,
    MAX_BUFFERED_EVENTS,
};
use anyhow::{bail, ensure, Context, Result};
use noq::{ClientConfig, Endpoint, ServerConfig, TransportConfig};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::verify_tls13_signature,
    DigitallySignedStruct, Error as TlsError, SignatureScheme,
};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
    time::Duration,
};
use subtle::ConstantTimeEq;

pub(crate) mod load;
mod transport;
pub(crate) use transport::generate_ed25519_cert;
use transport::{build_client_config, build_server_config, read_frame, write_frame};
#[cfg(test)]
pub(crate) use transport::{der_tlv, PinnedOrSelfSignedVerifier};
mod client;
pub(crate) use client::dispatch_manager_msg;
pub use client::QuicRunnerClient;

/// QUIC ALPN identifier for the manager ↔ runner channel.
pub const ALPN: &[u8] = b"wrq/runner/1";
/// Handshake version 2 requires the strict time-format payloads.
pub const PROTOCOL_VERSION: u16 = 2;
/// Capability flag: runner accepts `ManagerCommandV1::Exec` requests.
pub const CAP_EXEC_V1: u64 = 1 << 0;
/// Capability flag: runner supports sequenced telemetry streams.
pub const CAP_TELEMETRY_V1: u64 = 1 << 1;
pub(crate) const CAP_INVENTORY: u64 = 1 << 3;

/// Maximum frame size in bytes (96 MiB: covers 64 MiB base64-encoded archives and 16 MiB logs).
pub(crate) const MAX_FRAME_BYTES: usize = 96 * 1024 * 1024;
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const KEEP_ALIVE: Duration = Duration::from_secs(15);

/// Initial runner → manager handshake sent on stream 0.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Highest wire protocol version this runner speaks.
    pub protocol_version: u16,
    /// Bitflags of supported runner capabilities (`CAP_*`).
    pub capabilities: u64,
    /// Logical host name of this runner.
    pub host: String,
    /// Runner process instance identifier.
    pub instance: String,
    /// Human-readable runner build version.
    pub runner_version: String,
    /// Shared secret token checked in constant time by the manager.
    pub auth_token: String,
    /// Optional JSON-encoded `HostConfig` advertised for dynamic runner self-registration.
    pub host_config_json: Option<Vec<u8>>,
    /// Container platform advertised by this runner (e.g. `"linux/amd64"`).
    pub platform: String,
    /// Job kinds this runner accepts (defaults to all kinds when empty).
    pub kinds: Vec<wrq_core::JobKind>,
    /// Optional cloud enrollment credential (e.g. GCE instance identity JWT) for elastic hosts.
    #[serde(default)]
    pub enrollment_credential: Option<String>,
}

/// Manager → runner handshake reply sent on stream 0.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    /// Negotiated wire protocol version.
    pub protocol_version: u16,
    /// Negotiated capability bitflags.
    pub capabilities: u64,
    /// Manager identity string.
    pub manager_id: String,
    /// Last runner event sequence acknowledged by the manager (for replay on reconnect).
    pub ack_event_seq: u64,
}

/// Versioned manager → runner instruction envelope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ManagerMsg {
    /// Frozen V1 command set.
    V1(ManagerCommandV1),
}

/// Frozen V1 manager commands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ManagerCommandV1 {
    /// Execute a serialized `RunnerRequest` payload and return its serialized `RunnerReply`.
    Exec(Vec<u8>),
    /// Liveness probe carrying an opaque nonce.
    Ping(u64),
}

/// Versioned runner → manager reply/event envelope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunnerMsg {
    /// Frozen V1 reply/event set.
    V1(RunnerEventV1),
}

/// Frozen V1 runner replies and events.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunnerEventV1 {
    /// Serialized `RunnerReply` payload for a `ManagerCommandV1::Exec`.
    ExecReply(Vec<u8>),
    /// Liveness reply echoing the manager's nonce.
    Pong(u64),
    /// Protocol- or dispatch-level error message.
    Error(String),
}

/// Metadata for a runner currently connected to [`QuicRunnerHub`].
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectedRunner {
    /// Logical host name reported by the runner.
    pub host: String,
    /// Runner process instance identifier.
    pub instance: String,
    /// Runner build version string.
    pub runner_version: String,
    /// Negotiated capability bitflags.
    pub capabilities: u64,
    /// Remote UDP socket address of the runner connection.
    pub remote_addr: SocketAddr,
    /// Host configuration advertised during handshake for dynamic registration.
    pub host_config: Option<wrq_core::HostConfig>,
    /// Container platform advertised by this runner.
    pub platform: String,
    /// Job kinds accepted by this runner.
    pub kinds: Vec<wrq_core::JobKind>,
}

#[derive(Clone)]
pub(crate) enum RunnerConnection {
    Noq(noq::Connection),
    Iroh(iroh::endpoint::Connection),
}

impl RunnerConnection {
    fn is_open(&self) -> bool {
        match self {
            Self::Noq(conn) => conn.close_reason().is_none(),
            Self::Iroh(conn) => conn.close_reason().is_none(),
        }
    }

    fn close(&self, code: u32, reason: &[u8]) {
        match self {
            Self::Noq(conn) => conn.close(code.into(), reason),
            Self::Iroh(conn) => conn.close(code.into(), reason),
        }
    }

    async fn round_trip(&self, host: &str, msg: &ManagerMsg) -> Result<RunnerMsg> {
        match self {
            Self::Noq(conn) => {
                let (mut send, mut recv) = conn
                    .open_bi()
                    .await
                    .with_context(|| format!("open QUIC stream to runner `{host}`"))?;
                write_frame(&mut send, msg).await?;
                send.finish()?;
                read_frame(&mut recv).await
            }
            Self::Iroh(conn) => {
                let (mut send, mut recv) = conn
                    .open_bi()
                    .await
                    .with_context(|| format!("open iroh stream to runner `{host}`"))?;
                crate::runner_iroh::write_iroh_frame(&mut send, msg).await?;
                send.finish()?;
                crate::runner_iroh::read_iroh_frame(&mut recv).await
            }
        }
    }
}

pub(crate) struct PeerEntry {
    pub(crate) connection: RunnerConnection,
    pub(crate) info: ConnectedRunner,
    load: Option<load::Inbox>,
    inventory: Option<Arc<AtomicBool>>,
}

/// Manager-side QUIC/iroh listener and multi-runner connection registry.
pub struct QuicRunnerHub {
    endpoint: Option<Endpoint>,
    iroh_endpoint: Option<iroh::Endpoint>,
    local_addr: SocketAddr,
    cert_sha256: [u8; 32],
    allowed_identities: Arc<RwLock<BTreeMap<iroh_base::EndpointId, String>>>,
    enrollment: Option<Arc<crate::enrollment::EnrollmentAuthority>>,
    peers: Arc<RwLock<BTreeMap<String, PeerEntry>>>,
    ack_seqs: Arc<RwLock<BTreeMap<String, u64>>>,
    telemetry_inbox: Arc<Mutex<VecDeque<(String, SequencedTelemetryV1)>>>,
    registration_epoch: Arc<AtomicU64>,
    runtime: tokio::runtime::Handle,
    stop: Arc<AtomicBool>,
}

impl QuicRunnerHub {
    /// Bind a manager QUIC listener on `addr` using a fresh Ed25519 TLS 1.3 identity.
    pub fn bind(addr: SocketAddr, manager_id: String, auth_token: String) -> Result<Self> {
        let (cert, key, cert_sha256) = generate_ed25519_cert()?;
        let server_config = build_server_config(cert, key)?;
        let endpoint = Endpoint::server(server_config, addr)
            .with_context(|| format!("bind QUIC runner hub on {addr}"))?;
        let local_addr = endpoint.local_addr()?;
        let peers = Arc::new(RwLock::new(BTreeMap::new()));
        let ack_seqs = Arc::new(RwLock::new(BTreeMap::new()));
        let telemetry_inbox = Arc::new(Mutex::new(VecDeque::new()));
        let registration_epoch = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let runtime = tokio::runtime::Handle::current();

        let accept_endpoint = endpoint.clone();
        let accept_peers = Arc::clone(&peers);
        let accept_acks = Arc::clone(&ack_seqs);
        let accept_inbox = Arc::clone(&telemetry_inbox);
        let accept_epoch = Arc::clone(&registration_epoch);
        let accept_stop = Arc::clone(&stop);
        let accept_mgr = manager_id;
        let accept_token = auth_token;
        runtime.spawn(async move {
            while !accept_stop.load(Ordering::Relaxed) {
                let Some(incoming) = accept_endpoint.accept().await else {
                    break;
                };
                let peers = Arc::clone(&accept_peers);
                let ack_seqs = Arc::clone(&accept_acks);
                let inbox = Arc::clone(&accept_inbox);
                let epoch = Arc::clone(&accept_epoch);
                let manager_id = accept_mgr.clone();
                let auth_token = accept_token.clone();
                tokio::spawn(async move {
                    if let Err(error) = accept_runner(
                        incoming,
                        peers,
                        ack_seqs,
                        inbox,
                        epoch,
                        &manager_id,
                        &auth_token,
                    )
                    .await
                    {
                        eprintln!("wrq: runner QUIC connection rejected: {error:#}");
                    }
                });
            }
        });

        Ok(Self {
            endpoint: Some(endpoint),
            iroh_endpoint: None,
            local_addr,
            cert_sha256,
            allowed_identities: Arc::new(RwLock::new(BTreeMap::new())),
            enrollment: None,
            peers,
            ack_seqs,
            telemetry_inbox,
            registration_epoch,
            runtime,
            stop,
        })
    }

    /// Bind an iroh-only manager hub (no inbound UDP port required) on ALPN `wrq/runner/1`.
    pub async fn bind_iroh(
        secret_key: iroh_base::SecretKey,
        relay: crate::pool_config::IrohRelayConfig,
        allowed_identities: BTreeMap<iroh_base::EndpointId, String>,
        manager_id: String,
        auth_token: String,
    ) -> Result<Self> {
        Self::bind_iroh_with_enrollment(
            secret_key,
            relay,
            allowed_identities,
            None,
            manager_id,
            auth_token,
        )
        .await
    }

    /// Bind an iroh-only manager hub with an optional runtime elastic enrollment authority.
    pub async fn bind_iroh_with_enrollment(
        secret_key: iroh_base::SecretKey,
        relay: crate::pool_config::IrohRelayConfig,
        allowed_identities: BTreeMap<iroh_base::EndpointId, String>,
        enrollment: Option<Arc<crate::enrollment::EnrollmentAuthority>>,
        manager_id: String,
        auth_token: String,
    ) -> Result<Self> {
        let mut hub = Self {
            endpoint: None,
            iroh_endpoint: None,
            local_addr: SocketAddr::from(([0, 0, 0, 0], 0)),
            cert_sha256: [0u8; 32],
            allowed_identities: Arc::new(RwLock::new(BTreeMap::new())),
            enrollment: None,
            peers: Arc::new(RwLock::new(BTreeMap::new())),
            ack_seqs: Arc::new(RwLock::new(BTreeMap::new())),
            telemetry_inbox: Arc::new(Mutex::new(VecDeque::new())),
            registration_epoch: Arc::new(AtomicU64::new(0)),
            runtime: tokio::runtime::Handle::current(),
            stop: Arc::new(AtomicBool::new(false)),
        };
        hub.attach_iroh_with_enrollment(
            secret_key,
            relay,
            allowed_identities,
            enrollment,
            manager_id,
            auth_token,
        )
        .await?;
        Ok(hub)
    }

    /// Attach an iroh runner listener on ALPN `wrq/runner/1` alongside any existing `noq` listener.
    pub async fn attach_iroh(
        &mut self,
        secret_key: iroh_base::SecretKey,
        relay: crate::pool_config::IrohRelayConfig,
        allowed_identities: BTreeMap<iroh_base::EndpointId, String>,
        manager_id: String,
        auth_token: String,
    ) -> Result<iroh_base::EndpointId> {
        self.attach_iroh_with_enrollment(
            secret_key,
            relay,
            allowed_identities,
            None,
            manager_id,
            auth_token,
        )
        .await
    }

    /// Attach an iroh runner listener with an optional runtime elastic enrollment authority.
    pub async fn attach_iroh_with_enrollment(
        &mut self,
        secret_key: iroh_base::SecretKey,
        relay: crate::pool_config::IrohRelayConfig,
        mut allowed_identities: BTreeMap<iroh_base::EndpointId, String>,
        enrollment: Option<Arc<crate::enrollment::EnrollmentAuthority>>,
        manager_id: String,
        auth_token: String,
    ) -> Result<iroh_base::EndpointId> {
        if let Some(authority) = &enrollment {
            allowed_identities.extend(authority.active_identities());
        }
        let endpoint = crate::runner_iroh::bind_iroh_endpoint(secret_key, relay, true).await?;
        let id = endpoint.id();
        {
            let mut guard = self
                .allowed_identities
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = allowed_identities;
        }
        self.enrollment = enrollment.clone();
        let allowed = Arc::clone(&self.allowed_identities);
        let accept_endpoint = endpoint.clone();
        let accept_peers = Arc::clone(&self.peers);
        let accept_acks = Arc::clone(&self.ack_seqs);
        let accept_inbox = Arc::clone(&self.telemetry_inbox);
        let accept_epoch = Arc::clone(&self.registration_epoch);
        let accept_stop = Arc::clone(&self.stop);
        self.runtime.spawn(async move {
            while !accept_stop.load(Ordering::Relaxed) {
                let Some(incoming) = accept_endpoint.accept().await else {
                    break;
                };
                let allowed = Arc::clone(&allowed);
                let enrollment = enrollment.clone();
                let peers = Arc::clone(&accept_peers);
                let ack_seqs = Arc::clone(&accept_acks);
                let inbox = Arc::clone(&accept_inbox);
                let epoch = Arc::clone(&accept_epoch);
                let manager_id = manager_id.clone();
                let auth_token = auth_token.clone();
                tokio::spawn(async move {
                    if let Err(error) = crate::runner_iroh::accept_iroh_runner(
                        incoming,
                        allowed,
                        enrollment,
                        peers,
                        ack_seqs,
                        inbox,
                        epoch,
                        &manager_id,
                        &auth_token,
                    )
                    .await
                    {
                        eprintln!("wrq: runner iroh connection rejected: {error:#}");
                    }
                });
            }
        });
        self.iroh_endpoint = Some(endpoint);
        Ok(id)
    }

    /// Snapshot current runtime-enrolled elastic host membership when enrollment is enabled.
    pub fn enrollment_snapshot(&self) -> Option<crate::enrollment::EnrolledHosts> {
        self.enrollment.as_ref().map(|auth| auth.snapshot())
    }

    /// Configured `[[elastic]]` groups from the enrollment authority, when enabled.
    #[must_use]
    pub fn elastic_groups(&self) -> Vec<crate::pool_config::ElasticGroupConfig> {
        self.enrollment
            .as_ref()
            .map_or_else(Vec::new, |auth| auth.groups().to_vec())
    }

    /// Configured `spill_order` from the enrollment authority (or default when unset).
    #[must_use]
    pub fn spill_order(&self) -> Vec<crate::pool_config::SpillDestination> {
        self.enrollment
            .as_ref()
            .map_or_else(crate::pool_config::default_spill_order, |auth| {
                auth.spill_order().to_vec()
            })
    }

    /// Propagate a coordinator-owned lifecycle phase change into the hub's enrollment authority.
    pub fn sync_enrolled_phase(&self, host: &str, phase: crate::enrollment::ElasticHostPhase) {
        if let Some(auth) = &self.enrollment {
            auth.set_phase(host, phase);
        }
    }

    /// Revoke an enrolled host's iroh identity and close any active connection for it.
    pub fn revoke_host(&self, host: &str) {
        {
            let mut guard = self
                .allowed_identities
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.retain(|_, name| name != host);
        }
        let removed = {
            let mut guard = self
                .peers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(host)
        };
        if let Some(entry) = removed {
            entry.connection.close(1, b"host departed");
        }
        if let Some(auth) = &self.enrollment {
            let _ = auth.depart(host);
        }
    }

    /// Iroh endpoint identity of this hub when the iroh listener is enabled.
    pub fn iroh_endpoint_id(&self) -> Option<iroh_base::EndpointId> {
        self.iroh_endpoint.as_ref().map(iroh::Endpoint::id)
    }

    /// Full iroh addressing info for this hub (used for direct/loopback connections and tests).
    pub fn iroh_addr(&self) -> Option<iroh::EndpointAddr> {
        self.iroh_endpoint.as_ref().map(iroh::Endpoint::addr)
    }

    /// Last telemetry sequence number acknowledged for `host` (0 if none yet).
    pub fn ack_seq(&self, host: &str) -> u64 {
        let guard = self
            .ack_seqs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(host).copied().unwrap_or(0)
    }

    /// Drain all pushed telemetry events received from runners since the last drain.
    pub fn drain_telemetry(&self) -> Vec<(String, SequencedTelemetryV1)> {
        let mut guard = self
            .telemetry_inbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.drain(..).collect()
    }

    /// Monotonic counter incremented every time a runner registers or reconnects.
    pub fn registration_epoch(&self) -> u64 {
        self.registration_epoch.load(Ordering::Acquire)
    }

    /// Local UDP address bound by this hub.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// SHA-256 fingerprint of the hub's TLS 1.3 certificate (for client pinning).
    pub fn cert_sha256(&self) -> [u8; 32] {
        self.cert_sha256
    }

    /// Snapshot of all currently connected runners.
    pub fn connected_hosts(&self) -> Vec<ConnectedRunner> {
        let guard = self
            .peers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .values()
            .filter(|entry| entry.connection.is_open())
            .map(|entry| entry.info.clone())
            .collect()
    }

    /// Whether `host` has an active QUIC or iroh connection to this hub.
    pub fn is_connected(&self, host: &str) -> bool {
        let guard = self
            .peers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(host)
            .is_some_and(|entry| entry.connection.is_open())
    }

    pub(crate) fn inventory_changes(&self, host: &str) -> Option<Arc<AtomicBool>> {
        let peers = self
            .peers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let peer = peers.get(host).filter(|peer| peer.connection.is_open())?;
        peer.inventory.clone()
    }

    pub(crate) fn load_stream(&self, host: &str) -> Option<load::Inbox> {
        let peers = self
            .peers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let peer = peers.get(host).filter(|peer| peer.connection.is_open())?;
        peer.load.clone()
    }

    /// Send a liveness ping to a connected runner and verify the echoed nonce.
    pub async fn ping(&self, host: &str, nonce: u64) -> Result<()> {
        let reply = self
            .round_trip(host, &ManagerMsg::V1(ManagerCommandV1::Ping(nonce)))
            .await?;
        decode_ping_reply(host, nonce, reply)
    }

    /// Send a serialized `RunnerRequest` to `host` over QUIC and return the reply bytes.
    pub async fn exchange(&self, host: &str, request_bytes: Vec<u8>) -> Result<Vec<u8>> {
        let reply = self
            .round_trip(host, &ManagerMsg::V1(ManagerCommandV1::Exec(request_bytes)))
            .await?;
        decode_exec_reply(host, reply)
    }

    /// Synchronous bridge for [`Self::exchange`] when called from blocking coordinator threads.
    pub fn exchange_blocking(&self, host: &str, request_bytes: Vec<u8>) -> Result<Vec<u8>> {
        self.runtime.block_on(self.exchange(host, request_bytes))
    }

    /// Close the listener(s) and all active runner connections.
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(endpoint) = &self.endpoint {
            endpoint.close(0u32.into(), b"manager shutdown");
        }
        if let Some(iroh_endpoint) = self.iroh_endpoint.clone() {
            self.runtime.spawn(async move {
                iroh_endpoint.close().await;
            });
        }
    }

    async fn round_trip(&self, host: &str, msg: &ManagerMsg) -> Result<RunnerMsg> {
        let connection = {
            let guard = self
                .peers
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(host)
                .filter(|entry| entry.connection.is_open())
                .map(|entry| entry.connection.clone())
        }
        .with_context(|| format!("runner `{host}` is not connected over QUIC"))?;

        connection.round_trip(host, msg).await
    }
}

async fn accept_runner(
    incoming: noq::Incoming,
    peers: Arc<RwLock<BTreeMap<String, PeerEntry>>>,
    ack_seqs: Arc<RwLock<BTreeMap<String, u64>>>,
    telemetry_inbox: Arc<Mutex<VecDeque<(String, SequencedTelemetryV1)>>>,
    registration_epoch: Arc<AtomicU64>,
    manager_id: &str,
    auth_token: &str,
) -> Result<()> {
    let remote_addr = incoming.remote_address();
    let connection = incoming.await?;
    let (send, mut recv) = connection.accept_bi().await?;
    let hello: Hello = read_frame(&mut recv).await?;
    ensure!(
        hello.protocol_version == PROTOCOL_VERSION,
        "runner `{}` offered unsupported protocol version {}; manager requires {PROTOCOL_VERSION}",
        hello.host,
        hello.protocol_version
    );
    ensure!(!hello.host.trim().is_empty(), "runner host name is empty");
    let token_ok = bool::from(hello.auth_token.as_bytes().ct_eq(auth_token.as_bytes()));
    if !token_ok {
        connection.close(1u32.into(), b"unauthorized");
        bail!("runner `{}` failed authentication", hello.host);
    }

    let prior_ack = {
        let guard = ack_seqs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&hello.host).copied().unwrap_or(0)
    };
    let negotiated =
        hello.capabilities & (CAP_EXEC_V1 | CAP_TELEMETRY_V1 | load::CAP_LOAD | CAP_INVENTORY);
    let welcome = Welcome {
        protocol_version: PROTOCOL_VERSION,
        capabilities: negotiated,
        manager_id: manager_id.to_owned(),
        ack_event_seq: prior_ack,
    };
    let load = load::welcome(send, recv, &welcome).await?;

    let host_config = hello
        .host_config_json
        .as_deref()
        .map(serde_json::from_slice::<wrq_core::HostConfig>)
        .transpose()
        .context("decode runner host_config JSON")?;
    let host_name = hello.host.clone();
    let info = ConnectedRunner {
        host: hello.host.clone(),
        instance: hello.instance,
        runner_version: hello.runner_version,
        capabilities: negotiated,
        remote_addr,
        host_config,
        platform: hello.platform,
        kinds: hello.kinds,
    };
    let telemetry_conn = connection.clone();
    register_runner_connection(
        &peers,
        &registration_epoch,
        RunnerConnection::Noq(connection),
        info,
        load,
    );
    tokio::spawn(receive_telemetry_loop(
        host_name,
        telemetry_conn,
        ack_seqs,
        telemetry_inbox,
    ));
    Ok(())
}

pub(crate) fn register_runner_connection(
    peers: &Arc<RwLock<BTreeMap<String, PeerEntry>>>,
    registration_epoch: &Arc<AtomicU64>,
    connection: RunnerConnection,
    info: ConnectedRunner,
    load: Option<load::Inbox>,
) {
    let host = info.host.clone();
    // A replacement connection starts dirty. A delayed hint on the old connection
    // can never clear or modify the new peer's snapshot.
    let inventory = (info.capabilities & CAP_INVENTORY != 0).then(|| {
        let changed = Arc::new(AtomicBool::new(true));
        tokio::spawn(receive_inventory(connection.clone(), changed.clone()));
        changed
    });
    let previous = {
        let mut guard = peers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(
            host,
            PeerEntry {
                connection,
                info,
                load,
                inventory,
            },
        )
    };
    registration_epoch.fetch_add(1, Ordering::Release);
    if let Some(old) = previous {
        if let Some(changed) = old.inventory {
            changed.store(true, Ordering::Release);
        }
        old.connection.close(0, b"replaced by reconnect");
    }
}

async fn receive_inventory(connection: RunnerConnection, changed: Arc<AtomicBool>) {
    let stream = match &connection {
        RunnerConnection::Noq(conn) => conn.accept_uni().await,
        RunnerConnection::Iroh(conn) => conn.accept_uni().await,
    };
    if let Ok(mut recv) = stream {
        while let Ok(Some(_)) = recv.read(&mut [0; 64]).await {
            changed.store(true, Ordering::Release);
        }
        // Never keep treating a broken stream as evidence of an unchanged runner.
        connection.close(0, b"inventory stream ended");
    }
}

pub(crate) fn record_telemetry_batch(
    host: &str,
    batch: RunnerTelemetryBatchV1,
    ack_seqs: &Arc<RwLock<BTreeMap<String, u64>>>,
    telemetry_inbox: &Arc<Mutex<VecDeque<(String, SequencedTelemetryV1)>>>,
) -> u64 {
    let mut high = {
        let guard = ack_seqs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(host).copied().unwrap_or(0)
    };
    {
        let mut inbox = telemetry_inbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for event in batch.events {
            if event.seq > high {
                high = event.seq;
                if inbox.len() >= MAX_BUFFERED_EVENTS {
                    inbox.pop_front();
                }
                inbox.push_back((host.to_owned(), event));
            }
        }
    }
    {
        let mut guard = ack_seqs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(host.to_owned(), high);
    }
    high
}

async fn receive_telemetry_loop(
    host: String,
    connection: noq::Connection,
    ack_seqs: Arc<RwLock<BTreeMap<String, u64>>>,
    telemetry_inbox: Arc<Mutex<VecDeque<(String, SequencedTelemetryV1)>>>,
) {
    while let Ok((mut send, mut recv)) = connection.accept_bi().await {
        let Ok(batch) = read_frame::<RunnerTelemetryBatchV1>(&mut recv).await else {
            break;
        };
        let high = record_telemetry_batch(&host, batch, &ack_seqs, &telemetry_inbox);
        if write_frame(&mut send, &ManagerTelemetryAckV1 { ack_seq: high })
            .await
            .is_ok()
        {
            let _ = send.finish();
        }
    }
}

pub(crate) fn decode_ping_reply(host: &str, nonce: u64, reply: RunnerMsg) -> Result<()> {
    match reply {
        RunnerMsg::V1(RunnerEventV1::Pong(echo)) if echo == nonce => Ok(()),
        other => bail!("unexpected ping reply from {host}: {other:?}"),
    }
}

pub(crate) fn decode_exec_reply(host: &str, reply: RunnerMsg) -> Result<Vec<u8>> {
    match reply {
        RunnerMsg::V1(RunnerEventV1::ExecReply(bytes)) => Ok(bytes),
        RunnerMsg::V1(RunnerEventV1::Error(message)) => bail!("runner {host}: {message}"),
        other => bail!("unexpected exec reply from {host}: {other:?}"),
    }
}
