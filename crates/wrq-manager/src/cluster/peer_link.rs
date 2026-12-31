//! Authenticated mgr-to-mgr peer link over iroh on ALPN `wrq/peer/1`.
//!
//! Shares iroh endpoint construction and relay configuration with `runner_iroh`. Enforces mutual
//! mgr-identity allowlist verification before decoding any peer RPC, caps every RPC frame at
//! 16 MiB, and sanitizes transport failures to the exact contract message `"peer call failed"`.

use crate::{
    peer_blob::{
        accept_peer_blob_connection, fetch_verified_blob_over_stream, parse_sha256_digest,
        PeerBlobKind, PeerBlobLimits, PeerBlobRequest, PeerBlobStore, VerifiedBlob, PEER_BLOB_ALPN,
    },
    pool_config::IrohRelayConfig,
    runner_iroh::{apply_custom_relay, build_iroh_endpoint_with_alpns},
};
use anyhow::{bail, ensure, Context, Result};
use iroh::{Endpoint, EndpointAddr};
use iroh_base::{EndpointId, SecretKey};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
    time::Duration,
};
use tokio::sync::Semaphore;
use wrq_api::peer::types::{
    Accepted, Attempt, ClaimReply, ClaimRequest, CompleteReply, CompleteRequest, Grant, Offer,
    PolicySummary, QueueSyncAck, QueueSyncPush, Reason as PeerReason, RefusalDetail, Renew,
    Status as PeerStatus,
};

/// Dedicated ALPN for mgr-to-mgr peer links (distinct from runner ALPN `wrq/runner/1`).
pub const PEER_ALPN: &[u8] = b"wrq/peer/1";
/// Maximum peer RPC frame size in bytes (16 MiB per `mdbook/reference/peer-contract.md`).
pub const PEER_MAX_RPC_BYTES: usize = 16 * 1024 * 1024;
/// Exact sanitized transport failure message permitted across the peer boundary.
pub const PEER_CALL_FAILED: &str = "peer call failed";
const PEER_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const PEER_BLOB_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CONCURRENT_PEER_STREAMS: usize = 32;

/// Peer RPC request envelope over `wrq/peer/1` bi-streams.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PeerRpcRequest {
    /// Request the peer's read-only coarse policy summary for the authenticated caller.
    Policy,
    /// Owner-pushed `queue_sync` snapshot, delta, or freshness heartbeat.
    QueueSync(QueueSyncPush),
    /// Stealing site requests a claim on one entry from a fresh peer queue.
    Claim(ClaimRequest),
    /// Owner site offers a claimed attempt with initial lease grant.
    Offer(Offer),
    /// Owner site renews a live lease grant.
    Renew(Renew),
    /// Owner site reads an attempt's current state and held grant.
    Status(Attempt),
    /// Owner site requests cancellation of an attempt on its lease.
    Cancel(Attempt),
    /// Executor site pushes pre-expiry completion results and optional log blob metadata.
    Complete(CompleteRequest),
}

/// Peer RPC reply envelope over `wrq/peer/1` bi-streams.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PeerRpcReply {
    /// Coarse read-only policy summary for the caller.
    Policy(PolicySummary),
    /// Receiver acknowledgement for a `queue_sync` push.
    QueueSyncAck(QueueSyncAck),
    /// Owner claim decision (granted with `claim_id` or bounded refusal).
    Claim(ClaimReply),
    /// Executor offer decision (accepted with opaque `host_id` + held grant, or bounded refusal).
    Offer(std::result::Result<Accepted, RefusalDetail>),
    /// Executor renewal decision (updated held grant or bounded refusal).
    Renew(std::result::Result<Grant, RefusalDetail>),
    /// Executor status/cancel decision (current state + held grant or bounded refusal).
    Status(std::result::Result<PeerStatus, RefusalDetail>),
    /// Owner completion acknowledgement (`accepted` or `rejected`).
    Complete(CompleteReply),
    /// Sanitized transport failure (`PEER_CALL_FAILED` only; never local diagnostics).
    Failed(String),
}

/// Handler implemented by a coordinator to serve inbound allowlisted peer RPCs.
pub trait PeerHandler: Send + Sync + 'static {
    /// Return the coarse read-only policy summary for `caller`.
    fn policy(&self, caller: EndpointId) -> Result<PolicySummary>;
    /// Apply an owner-pushed `queue_sync` message from `caller`.
    fn queue_sync(&self, caller: EndpointId, push: QueueSyncPush) -> Result<QueueSyncAck>;
    /// Handle an inbound `claim` request from `caller`.
    fn claim(&self, _caller: EndpointId, _req: ClaimRequest) -> Result<ClaimReply> {
        Ok(ClaimReply {
            granted: false,
            claim_id: None,
            refusal: Some(wrq_api::peer::types::ClaimRefusalReason::Policy),
        })
    }
    /// Handle an inbound `offer` request from `caller`.
    fn offer(
        &self,
        _caller: EndpointId,
        _offer: Offer,
    ) -> Result<std::result::Result<Accepted, RefusalDetail>> {
        Ok(Err(RefusalDetail {
            reason: PeerReason::Policy,
            decision_grant: None,
        }))
    }
    /// Handle an inbound `renew` request from `caller`.
    fn renew(
        &self,
        _caller: EndpointId,
        _renew: Renew,
    ) -> Result<std::result::Result<Grant, RefusalDetail>> {
        Ok(Err(RefusalDetail {
            reason: PeerReason::UnknownAttempt,
            decision_grant: None,
        }))
    }
    /// Handle an inbound `status` request from `caller`.
    fn status(
        &self,
        _caller: EndpointId,
        _attempt: Attempt,
    ) -> Result<std::result::Result<PeerStatus, RefusalDetail>> {
        Ok(Err(RefusalDetail {
            reason: PeerReason::UnknownAttempt,
            decision_grant: None,
        }))
    }
    /// Handle an inbound `cancel` request from `caller`.
    fn cancel(
        &self,
        _caller: EndpointId,
        _attempt: Attempt,
    ) -> Result<std::result::Result<PeerStatus, RefusalDetail>> {
        Ok(Err(RefusalDetail {
            reason: PeerReason::UnknownAttempt,
            decision_grant: None,
        }))
    }
    /// Handle an inbound `complete` push from `caller`.
    fn complete(&self, _caller: EndpointId, _req: CompleteRequest) -> Result<CompleteReply> {
        Ok(CompleteReply {
            status: wrq_api::peer::types::CompleteStatus::Rejected,
        })
    }
}

/// Bidirectional authenticated iroh peer link on ALPN `wrq/peer/1` (and optionally
/// `wrq/peer-blob/1` for content-addressed archive and log blob transfers).
pub struct PeerLink {
    endpoint: Endpoint,
    relay: IrohRelayConfig,
    allowlist: Arc<RwLock<BTreeSet<EndpointId>>>,
    rpc_conns: Arc<RwLock<BTreeMap<EndpointId, iroh::endpoint::Connection>>>,
    blob_conns: Arc<RwLock<BTreeMap<EndpointId, iroh::endpoint::Connection>>>,
    blob_limits: PeerBlobLimits,
    stop: Arc<AtomicBool>,
}

impl PeerLink {
    /// Bind an iroh peer endpoint using the coordinator's mgr `secret_key` on ALPN `wrq/peer/1`.
    pub async fn bind(
        secret_key: SecretKey,
        relay: IrohRelayConfig,
        allowlist: BTreeSet<EndpointId>,
        handler: Arc<dyn PeerHandler>,
    ) -> Result<Self> {
        Self::bind_with_blobs(
            secret_key,
            relay,
            allowlist,
            handler,
            None,
            PeerBlobLimits::default(),
        )
        .await
    }

    /// Bind an iroh peer endpoint on ALPN `wrq/peer/1` and (when `blob_store` is `Some`) also on
    /// `wrq/peer-blob/1` for authorized archive and bounded log blob transfers.
    pub async fn bind_with_blobs(
        secret_key: SecretKey,
        relay: IrohRelayConfig,
        allowlist: BTreeSet<EndpointId>,
        handler: Arc<dyn PeerHandler>,
        blob_store: Option<Arc<dyn PeerBlobStore>>,
        blob_limits: PeerBlobLimits,
    ) -> Result<Self> {
        let alpns: &[&[u8]] = if blob_store.is_some() {
            &[PEER_ALPN, PEER_BLOB_ALPN]
        } else {
            &[PEER_ALPN]
        };
        let endpoint = build_iroh_endpoint_with_alpns(secret_key, relay.clone(), alpns)
            .bind()
            .await
            .context("bind iroh peer endpoint")?;
        let allowlist = Arc::new(RwLock::new(allowlist));
        let stop = Arc::new(AtomicBool::new(false));
        let runtime = tokio::runtime::Handle::current();

        let accept_ep = endpoint.clone();
        let accept_allow = Arc::clone(&allowlist);
        let accept_stop = Arc::clone(&stop);
        runtime.spawn(async move {
            while !accept_stop.load(Ordering::Relaxed) {
                let Some(incoming) = accept_ep.accept().await else {
                    break;
                };
                let allow = Arc::clone(&accept_allow);
                let handler = Arc::clone(&handler);
                let blob_store = blob_store.clone();
                tokio::spawn(async move {
                    if let Err(error) =
                        accept_peer_connection(incoming, allow, handler, blob_store, blob_limits)
                            .await
                    {
                        eprintln!("wrq: peer connection rejected: {error:#}");
                    }
                });
            }
        });

        Ok(Self {
            endpoint,
            relay,
            allowlist,
            rpc_conns: Arc::new(RwLock::new(BTreeMap::new())),
            blob_conns: Arc::new(RwLock::new(BTreeMap::new())),
            blob_limits,
            stop,
        })
    }

    /// This coordinator's iroh endpoint identity (equal to its mgr identity).
    pub fn endpoint_id(&self) -> EndpointId {
        self.endpoint.id()
    }

    /// Full addressing info for this peer endpoint (used in loopback tests and direct dialing).
    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    /// Fetch the read-only coarse `policy` summary from an allowlisted peer.
    pub async fn call_policy(&self, peer: impl Into<EndpointAddr>) -> Result<PolicySummary> {
        let reply = self
            .round_trip(peer.into(), &PeerRpcRequest::Policy)
            .await?;
        decode_policy_reply(reply)
    }

    /// Push a filtered `queue_sync` snapshot, delta, or heartbeat to an allowlisted peer.
    pub async fn push_queue_sync(
        &self,
        peer: impl Into<EndpointAddr>,
        push: QueueSyncPush,
    ) -> Result<QueueSyncAck> {
        let reply = self
            .round_trip(peer.into(), &PeerRpcRequest::QueueSync(push))
            .await?;
        decode_queue_sync_reply(reply)
    }

    /// Send a steal `claim` request to an allowlisted owner peer.
    pub async fn call_claim(
        &self,
        peer: impl Into<EndpointAddr>,
        req: ClaimRequest,
    ) -> Result<ClaimReply> {
        match self
            .round_trip(peer.into(), &PeerRpcRequest::Claim(req))
            .await?
        {
            PeerRpcReply::Claim(reply) => Ok(reply),
            PeerRpcReply::Failed(msg) => bail!("{msg}"),
            other => bail!("unexpected peer claim reply: {other:?}"),
        }
    }

    /// Send an `offer` RPC to an allowlisted executor peer.
    pub async fn call_offer(
        &self,
        peer: impl Into<EndpointAddr>,
        offer: Offer,
    ) -> Result<std::result::Result<Accepted, RefusalDetail>> {
        match self
            .round_trip(peer.into(), &PeerRpcRequest::Offer(offer))
            .await?
        {
            PeerRpcReply::Offer(reply) => Ok(reply),
            PeerRpcReply::Failed(msg) => bail!("{msg}"),
            other => bail!("unexpected peer offer reply: {other:?}"),
        }
    }

    /// Send a `renew` RPC to an allowlisted executor peer.
    pub async fn call_renew(
        &self,
        peer: impl Into<EndpointAddr>,
        renew: Renew,
    ) -> Result<std::result::Result<Grant, RefusalDetail>> {
        match self
            .round_trip(peer.into(), &PeerRpcRequest::Renew(renew))
            .await?
        {
            PeerRpcReply::Renew(reply) => Ok(reply),
            PeerRpcReply::Failed(msg) => bail!("{msg}"),
            other => bail!("unexpected peer renew reply: {other:?}"),
        }
    }

    /// Read an attempt's `status` from an allowlisted executor peer.
    pub async fn call_status(
        &self,
        peer: impl Into<EndpointAddr>,
        attempt: Attempt,
    ) -> Result<std::result::Result<PeerStatus, RefusalDetail>> {
        match self
            .round_trip(peer.into(), &PeerRpcRequest::Status(attempt))
            .await?
        {
            PeerRpcReply::Status(reply) => Ok(reply),
            PeerRpcReply::Failed(msg) => bail!("{msg}"),
            other => bail!("unexpected peer status reply: {other:?}"),
        }
    }

    /// Send a `cancel` RPC to an allowlisted executor peer.
    pub async fn call_cancel(
        &self,
        peer: impl Into<EndpointAddr>,
        attempt: Attempt,
    ) -> Result<std::result::Result<PeerStatus, RefusalDetail>> {
        match self
            .round_trip(peer.into(), &PeerRpcRequest::Cancel(attempt))
            .await?
        {
            PeerRpcReply::Status(reply) => Ok(reply),
            PeerRpcReply::Failed(msg) => bail!("{msg}"),
            other => bail!("unexpected peer cancel reply: {other:?}"),
        }
    }

    /// Push a `complete` result to an allowlisted owner peer.
    pub async fn call_complete(
        &self,
        peer: impl Into<EndpointAddr>,
        req: CompleteRequest,
    ) -> Result<CompleteReply> {
        match self
            .round_trip(peer.into(), &PeerRpcRequest::Complete(req))
            .await?
        {
            PeerRpcReply::Complete(reply) => Ok(reply),
            PeerRpcReply::Failed(msg) => bail!("{msg}"),
            other => bail!("unexpected peer complete reply: {other:?}"),
        }
    }

    /// Fetch and hash-verify an authorized job input archive from an allowlisted owner peer.
    pub async fn fetch_archive(
        &self,
        peer: impl Into<EndpointAddr>,
        attempt_id: impl Into<String>,
        content_hash: impl Into<String>,
        dest_dir: &Path,
    ) -> Result<VerifiedBlob> {
        self.fetch_blob(
            peer,
            PeerBlobRequest {
                kind: PeerBlobKind::JobArchive,
                attempt_id: attempt_id.into(),
                content_hash: content_hash.into(),
            },
            dest_dir,
        )
        .await
    }

    /// Fetch and hash-verify an authorized bounded final job log blob from an allowlisted executor.
    pub async fn fetch_log_blob(
        &self,
        peer: impl Into<EndpointAddr>,
        attempt_id: impl Into<String>,
        content_hash: impl Into<String>,
        dest_dir: &Path,
    ) -> Result<VerifiedBlob> {
        self.fetch_blob(
            peer,
            PeerBlobRequest {
                kind: PeerBlobKind::JobLog,
                attempt_id: attempt_id.into(),
                content_hash: content_hash.into(),
            },
            dest_dir,
        )
        .await
    }

    /// Fetch and verify a content-addressed peer blob into `dest_dir` over ALPN `wrq/peer-blob/1`.
    pub async fn fetch_blob(
        &self,
        peer: impl Into<EndpointAddr>,
        req: PeerBlobRequest,
        dest_dir: &Path,
    ) -> Result<VerifiedBlob> {
        ensure!(!req.attempt_id.is_empty(), "attempt_id must not be empty");
        parse_sha256_digest(&req.content_hash)?;
        let peer = peer.into();
        let allowed = {
            let guard = self
                .allowlist
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.contains(&peer.id)
        };
        ensure!(
            allowed,
            "peer `{}` is not in the local peer allowlist",
            peer.id
        );
        let target = apply_custom_relay(peer, &self.relay);
        let peer_id = target.id;
        let limits = self.blob_limits;
        let (mut send, mut recv, conn) = tokio::time::timeout(
            PEER_BLOB_CONNECT_TIMEOUT,
            self.open_peer_stream(&self.blob_conns, target, PEER_BLOB_ALPN, "wrq/peer-blob/1"),
        )
        .await
        .context("peer blob connect timed out")??;
        let result =
            fetch_verified_blob_over_stream(&mut send, &mut recv, &req, limits, dest_dir).await;
        if result.is_err() {
            evict_peer_conn(&self.blob_conns, peer_id, conn.stable_id());
        }
        result
    }

    /// Close the peer endpoint, drop cached peer connections, and stop accepting connections.
    pub async fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.rpc_conns
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.blob_conns
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.endpoint.close().await;
    }

    async fn open_peer_stream(
        &self,
        pool: &RwLock<BTreeMap<EndpointId, iroh::endpoint::Connection>>,
        target: EndpointAddr,
        alpn: &'static [u8],
        alpn_name: &str,
    ) -> Result<(
        iroh::endpoint::SendStream,
        iroh::endpoint::RecvStream,
        iroh::endpoint::Connection,
    )> {
        let peer_id = target.id;
        let cached = pool
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&peer_id)
            .filter(|conn| conn.close_reason().is_none())
            .cloned();
        if let Some(conn) = cached {
            if let Ok((send, recv)) = conn.open_bi().await {
                return Ok((send, recv, conn));
            }
            evict_peer_conn(pool, peer_id, conn.stable_id());
        }
        let conn = self
            .endpoint
            .connect(target, alpn)
            .await
            .with_context(|| format!("connect peer `{peer_id}` on {alpn_name}"))?;
        let (send, recv) = conn.open_bi().await?;
        pool.write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(peer_id, conn.clone());
        Ok((send, recv, conn))
    }

    async fn round_trip(
        &self,
        peer: EndpointAddr,
        request: &PeerRpcRequest,
    ) -> Result<PeerRpcReply> {
        let allowed = {
            let guard = self
                .allowlist
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.contains(&peer.id)
        };
        ensure!(
            allowed,
            "peer `{}` is not in the local peer allowlist",
            peer.id
        );
        let target = apply_custom_relay(peer, &self.relay);
        let peer_id = target.id;
        let (mut send, mut recv, conn) = tokio::time::timeout(
            PEER_RPC_TIMEOUT,
            self.open_peer_stream(&self.rpc_conns, target, PEER_ALPN, "wrq/peer/1"),
        )
        .await
        .context("peer RPC timed out")??;
        let io_res = tokio::time::timeout(PEER_RPC_TIMEOUT, async {
            write_peer_frame(&mut send, request).await?;
            send.finish()?;
            let reply: PeerRpcReply = read_peer_frame(&mut recv).await?;
            Ok::<_, anyhow::Error>(reply)
        })
        .await;
        let result = io_res.context("peer RPC timed out").and_then(|res| res);
        if result.is_err() {
            evict_peer_conn(&self.rpc_conns, peer_id, conn.stable_id());
        }
        result
    }
}

fn evict_peer_conn(
    pool: &RwLock<BTreeMap<EndpointId, iroh::endpoint::Connection>>,
    peer_id: EndpointId,
    stable_id: usize,
) {
    let removed = {
        let mut guard = pool
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard
            .get(&peer_id)
            .is_some_and(|conn| conn.stable_id() == stable_id)
        {
            guard.remove(&peer_id)
        } else {
            None
        }
    };
    if let Some(conn) = removed {
        conn.close(0u32.into(), b"evict");
    }
}

async fn accept_peer_connection(
    incoming: iroh::endpoint::Incoming,
    allowlist: Arc<RwLock<BTreeSet<EndpointId>>>,
    handler: Arc<dyn PeerHandler>,
    blob_store: Option<Arc<dyn PeerBlobStore>>,
    blob_limits: PeerBlobLimits,
) -> Result<()> {
    let connection = incoming.await?;
    let remote_id = connection.remote_id();
    let allowed = {
        let guard = allowlist
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.contains(&remote_id)
    };
    if !allowed {
        connection.close(1u32.into(), b"peer not allowlisted");
        bail!("unallowlisted peer `{remote_id}` rejected before RPC decode");
    }
    if let (true, Some(store)) = (connection.alpn() == PEER_BLOB_ALPN, blob_store) {
        return accept_peer_blob_connection(connection, remote_id, store, blob_limits).await;
    }
    let permits = Arc::new(Semaphore::new(MAX_CONCURRENT_PEER_STREAMS));
    while let Ok((mut send, mut recv)) = connection.accept_bi().await {
        let Ok(permit) = Arc::clone(&permits).acquire_owned().await else {
            break;
        };
        let handler = Arc::clone(&handler);
        tokio::spawn(async move {
            let _permit = permit;
            let frame = tokio::time::timeout(
                PEER_RPC_TIMEOUT,
                read_peer_frame::<PeerRpcRequest>(&mut recv),
            )
            .await;
            let reply = match frame {
                Ok(Ok(request)) => tokio::task::spawn_blocking(move || {
                    dispatch_peer_rpc(remote_id, request, &*handler)
                })
                .await
                .unwrap_or_else(|_| PeerRpcReply::Failed(PEER_CALL_FAILED.to_owned())),
                Ok(Err(_)) | Err(_) => PeerRpcReply::Failed(PEER_CALL_FAILED.to_owned()),
            };
            if write_peer_frame(&mut send, &reply).await.is_ok() {
                let _ = send.finish();
            }
        });
    }
    Ok(())
}

pub(crate) fn decode_policy_reply(reply: PeerRpcReply) -> Result<PolicySummary> {
    match reply {
        PeerRpcReply::Policy(summary) => Ok(summary),
        PeerRpcReply::Failed(msg) => bail!("{msg}"),
        other => bail!("unexpected peer policy reply: {other:?}"),
    }
}

pub(crate) fn decode_queue_sync_reply(reply: PeerRpcReply) -> Result<QueueSyncAck> {
    match reply {
        PeerRpcReply::QueueSyncAck(ack) => Ok(ack),
        PeerRpcReply::Failed(msg) => bail!("{msg}"),
        other => bail!("unexpected peer queue_sync reply: {other:?}"),
    }
}

fn sanitize_reply<T>(result: Result<T>, wrap: fn(T) -> PeerRpcReply) -> PeerRpcReply {
    result.map_or_else(|_| PeerRpcReply::Failed(PEER_CALL_FAILED.to_owned()), wrap)
}

fn dispatch_peer_rpc(
    caller: EndpointId,
    request: PeerRpcRequest,
    handler: &dyn PeerHandler,
) -> PeerRpcReply {
    match request {
        PeerRpcRequest::Policy => sanitize_reply(handler.policy(caller), PeerRpcReply::Policy),
        PeerRpcRequest::QueueSync(push) => {
            sanitize_reply(handler.queue_sync(caller, push), PeerRpcReply::QueueSyncAck)
        }
        PeerRpcRequest::Claim(req) => {
            sanitize_reply(handler.claim(caller, req), PeerRpcReply::Claim)
        }
        PeerRpcRequest::Offer(offer) => {
            sanitize_reply(handler.offer(caller, offer), PeerRpcReply::Offer)
        }
        PeerRpcRequest::Renew(renew) => {
            sanitize_reply(handler.renew(caller, renew), PeerRpcReply::Renew)
        }
        PeerRpcRequest::Status(attempt) => {
            sanitize_reply(handler.status(caller, attempt), PeerRpcReply::Status)
        }
        PeerRpcRequest::Cancel(attempt) => {
            sanitize_reply(handler.cancel(caller, attempt), PeerRpcReply::Status)
        }
        PeerRpcRequest::Complete(req) => {
            sanitize_reply(handler.complete(caller, req), PeerRpcReply::Complete)
        }
    }
}

pub(crate) fn encode_peer_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(msg).context("encode peer JSON frame")?;
    ensure!(
        payload.len() <= PEER_MAX_RPC_BYTES,
        "peer RPC frame exceeds 16 MiB cap ({} > {PEER_MAX_RPC_BYTES})",
        payload.len()
    );
    Ok(payload)
}

async fn write_peer_frame<T: Serialize>(
    send: &mut iroh::endpoint::SendStream,
    msg: &T,
) -> Result<()> {
    let payload = encode_peer_frame(msg)?;
    let len = u32::try_from(payload.len()).context("peer frame length exceeds u32")?;
    send.write_all(&len.to_be_bytes()).await?;
    send.write_all(&payload).await?;
    Ok(())
}

async fn read_peer_frame<T: DeserializeOwned>(recv: &mut iroh::endpoint::RecvStream) -> Result<T> {
    let mut header = [0u8; 4];
    recv.read_exact(&mut header).await?;
    let len =
        usize::try_from(u32::from_be_bytes(header)).context("peer frame length overflows usize")?;
    ensure!(
        len <= PEER_MAX_RPC_BYTES,
        "incoming peer RPC frame exceeds 16 MiB cap ({len} > {PEER_MAX_RPC_BYTES})"
    );
    let mut payload = vec![0u8; len];
    recv.read_exact(&mut payload).await?;
    serde_json::from_slice(&payload).context("decode peer JSON frame")
}
