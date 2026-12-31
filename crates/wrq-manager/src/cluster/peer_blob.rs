//! Separate content-addressed blob transfer over iroh on ALPN `wrq/peer-blob/1`.
//!
//! Serves job input archives to the authenticated executor of a live accepted offer and bounded
//! final job log blobs to the authenticated owner of a finished attempt, enforcing size caps and
//! full SHA-256 content-hash verification before any bytes are committed or unpacked.

use anyhow::{bail, ensure, Context, Result};
use iroh_base::EndpointId;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Semaphore,
};

/// Dedicated ALPN for peer content-addressed blob transfers (separate from `wrq/peer/1`).
pub const PEER_BLOB_ALPN: &[u8] = b"wrq/peer-blob/1";
/// Default maximum job input archive size accepted or served over the peer blob channel (256 MiB).
pub const DEFAULT_MAX_PEER_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
/// Default maximum bounded final job log blob size accepted or served over the peer blob channel (16 MiB).
pub const DEFAULT_MAX_PEER_LOG_BYTES: u64 = 16 * 1024 * 1024;
const MAX_BLOB_HEADER_BYTES: usize = 4096;
const BLOB_CHUNK_BYTES: usize = 64 * 1024;
const BLOB_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CONCURRENT_BLOB_STREAMS: usize = 16;

/// Direction and content class of a peer blob transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerBlobKind {
    /// Self-sufficient job input archive fetched by the authenticated executor of a live offer.
    JobArchive,
    /// Bounded final job log blob fetched by the authenticated owner of a finished attempt.
    JobLog,
}

/// Request header sent by the fetching peer on a `wrq/peer-blob/1` bi-stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerBlobRequest {
    /// Whether fetching a job input archive or a bounded final job log blob.
    pub kind: PeerBlobKind,
    /// Opaque attempt identity binding the authorization check.
    pub attempt_id: String,
    /// Expected content hash in `"sha256:<64-lowercase-hex>"` form.
    pub content_hash: String,
}

/// Bounded refusal reasons permitted across the peer blob boundary (never local diagnostics).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerBlobRefusal {
    /// Caller is not authorized for this `(kind, attempt_id, content_hash)` or offer is not live.
    Unauthorized,
    /// Blob file is no longer available on disk.
    NotFound,
    /// Blob exceeds the configured size cap for its kind.
    Oversize,
    /// Generic sanitized failure (`peer call failed` equivalent).
    Failed,
}

/// Response header sent before any blob payload bytes on a `wrq/peer-blob/1` bi-stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PeerBlobHeader {
    /// Transfer authorized; exactly `size_bytes` of raw blob payload follow on the stream.
    Ok {
        /// Exact byte length of the blob payload that follows.
        size_bytes: u64,
    },
    /// Transfer refused with a bounded reason and zero payload bytes.
    Refused {
        /// Bounded refusal reason.
        reason: PeerBlobRefusal,
    },
}

/// Size caps enforced in both directions on the peer blob channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerBlobLimits {
    /// Maximum job input archive size in bytes.
    pub max_archive_bytes: u64,
    /// Maximum bounded final job log blob size in bytes.
    pub max_log_bytes: u64,
}

impl Default for PeerBlobLimits {
    fn default() -> Self {
        Self {
            max_archive_bytes: DEFAULT_MAX_PEER_ARCHIVE_BYTES,
            max_log_bytes: DEFAULT_MAX_PEER_LOG_BYTES,
        }
    }
}

impl PeerBlobLimits {
    /// Maximum allowed byte length for `kind`.
    #[must_use]
    pub const fn cap_for(self, kind: PeerBlobKind) -> u64 {
        match kind {
            PeerBlobKind::JobArchive => self.max_archive_bytes,
            PeerBlobKind::JobLog => self.max_log_bytes,
        }
    }
}

/// Authorized opened local blob file ready to be streamed to the requesting peer (no second open).
#[derive(Debug)]
pub struct AuthorizedBlob {
    /// Already-opened regular file descriptor (`O_NOFOLLOW | O_NONBLOCK`).
    pub file: File,
    /// Verified file byte length from `fstat` on `file`.
    pub size_bytes: u64,
}

/// Verified blob persisted atomically after full size-cap and SHA-256 verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedBlob {
    /// Path where the verified blob was persisted.
    pub path: PathBuf,
    /// Exact verified byte length.
    pub size_bytes: u64,
    /// Verified content hash (`"sha256:<64-lowercase-hex>"`).
    pub content_hash: String,
}

/// Manager-side authorization and file lookup interface for outbound peer blob transfers.
pub trait PeerBlobStore: Send + Sync + 'static {
    /// Authorize `caller` for `req` and return the opened local file to stream, or a bounded refusal.
    fn open_authorized_blob(
        &self,
        caller: EndpointId,
        req: &PeerBlobRequest,
        limits: PeerBlobLimits,
    ) -> std::result::Result<AuthorizedBlob, PeerBlobRefusal>;
}

#[derive(Clone, Debug)]
struct ArchiveGrant {
    executor: EndpointId,
    content_hash: String,
    path: PathBuf,
    expires_at: wrq_core::UnixMillis,
}

#[derive(Clone, Debug)]
struct LogGrant {
    owner: EndpointId,
    content_hash: String,
    path: PathBuf,
}

/// Thread-safe registry of live archive grants (owner -> executor) and finished log grants
/// (executor -> owner) used by coordinators to authorize peer blob fetches.
#[derive(Default)]
pub struct PeerBlobRegistry {
    archives: RwLock<BTreeMap<String, ArchiveGrant>>,
    logs: RwLock<BTreeMap<String, LogGrant>>,
    clock: RwLock<Option<wrq_core::UnixMillis>>,
}

impl PeerBlobRegistry {
    /// Create an empty blob authorization registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Override the current Unix millisecond clock (for deterministic tests).
    pub fn set_clock_ms(&self, now_ms: Option<u64>) {
        *self
            .clock
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            now_ms.map(wrq_core::UnixMillis::from_millis);
    }

    fn now(&self) -> wrq_core::UnixMillis {
        if let Some(fixed) = *self
            .clock
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return fixed;
        }
        crate::service::now_unix()
    }

    /// Authorize `executor` to fetch the job input archive for `attempt_id` while the accepted
    /// offer is live (`now_ms < expires_at_ms`).
    pub fn authorize_archive(
        &self,
        executor: EndpointId,
        attempt_id: impl Into<String>,
        content_hash: impl Into<String>,
        path: PathBuf,
        expires_at_ms: u64,
    ) -> Result<()> {
        let attempt_id = attempt_id.into();
        ensure!(!attempt_id.is_empty(), "attempt_id must not be empty");
        let content_hash = content_hash.into();
        parse_sha256_digest(&content_hash)?;
        self.archives
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                attempt_id,
                ArchiveGrant {
                    executor,
                    content_hash,
                    path,
                    expires_at: wrq_core::UnixMillis::from_millis(expires_at_ms),
                },
            );
        Ok(())
    }

    /// Revoke a job input archive grant (when the offer expires, cancels, or finishes).
    pub fn revoke_archive(&self, attempt_id: &str) {
        self.archives
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(attempt_id);
    }

    /// Authorize `owner` to fetch the bounded final job log blob for finished `attempt_id`.
    pub fn authorize_log(
        &self,
        owner: EndpointId,
        attempt_id: impl Into<String>,
        content_hash: impl Into<String>,
        path: PathBuf,
    ) -> Result<()> {
        let attempt_id = attempt_id.into();
        ensure!(!attempt_id.is_empty(), "attempt_id must not be empty");
        let content_hash = content_hash.into();
        parse_sha256_digest(&content_hash)?;
        self.logs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                attempt_id,
                LogGrant {
                    owner,
                    content_hash,
                    path,
                },
            );
        Ok(())
    }

    /// Revoke a finished job log blob grant (after delivery is accepted/rejected or expires).
    pub fn revoke_log(&self, attempt_id: &str) {
        self.logs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(attempt_id);
    }
}

impl PeerBlobStore for PeerBlobRegistry {
    fn open_authorized_blob(
        &self,
        caller: EndpointId,
        req: &PeerBlobRequest,
        limits: PeerBlobLimits,
    ) -> std::result::Result<AuthorizedBlob, PeerBlobRefusal> {
        if parse_sha256_digest(&req.content_hash).is_err() || req.attempt_id.is_empty() {
            return Err(PeerBlobRefusal::Unauthorized);
        }
        let path = match req.kind {
            PeerBlobKind::JobArchive => {
                let guard = self
                    .archives
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let grant = guard
                    .get(&req.attempt_id)
                    .ok_or(PeerBlobRefusal::Unauthorized)?;
                if grant.executor != caller
                    || !constant_time_hash_eq(&grant.content_hash, &req.content_hash)
                    || self.now() >= grant.expires_at
                {
                    return Err(PeerBlobRefusal::Unauthorized);
                }
                grant.path.clone()
            }
            PeerBlobKind::JobLog => {
                let guard = self
                    .logs
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let grant = guard
                    .get(&req.attempt_id)
                    .ok_or(PeerBlobRefusal::Unauthorized)?;
                if grant.owner != caller
                    || !constant_time_hash_eq(&grant.content_hash, &req.content_hash)
                {
                    return Err(PeerBlobRefusal::Unauthorized);
                }
                grant.path.clone()
            }
        };
        open_regular_blob(&path, limits.cap_for(req.kind))
    }
}

/// Open a regular file once without following symlinks or blocking on FIFOs, verifying size cap
/// against the opened descriptor (`fstat`).
pub(crate) fn open_regular_blob(
    path: &Path,
    cap: u64,
) -> std::result::Result<AuthorizedBlob, PeerBlobRefusal> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_err| PeerBlobRefusal::NotFound)?;
    let meta = file.metadata().map_err(|_err| PeerBlobRefusal::NotFound)?;
    if !meta.is_file() {
        return Err(PeerBlobRefusal::NotFound);
    }
    let size_bytes = meta.len();
    if size_bytes > cap {
        return Err(PeerBlobRefusal::Oversize);
    }
    Ok(AuthorizedBlob { file, size_bytes })
}

/// Compute `"sha256:<64-lowercase-hex>"` over a byte slice.
#[must_use]
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    format_sha256_digest(digest.as_slice())
}

/// Compute `"sha256:<64-lowercase-hex>"` over a file on disk using bounded streaming reads.
pub fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let mut file =
        File::open(path).with_context(|| format!("open blob for hashing {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; BLOB_CHUNK_BYTES];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let chunk = buf.get(..n).context("sha256_file slice out of bounds")?;
        hasher.update(chunk);
        total = total
            .checked_add(n as u64)
            .context("sha256_file size overflow")?;
    }
    Ok((format_sha256_digest(hasher.finalize().as_slice()), total))
}

/// Parse and validate a `"sha256:<64-lowercase-hex>"` content digest into its 32 raw bytes.
pub fn parse_sha256_digest(value: &str) -> Result<[u8; 32]> {
    let hex = value
        .strip_prefix("sha256:")
        .context("content hash must use sha256:<hex> format")?;
    ensure!(
        hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "content hash must be 64 lowercase hex characters"
    );
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(hex.as_bytes().chunks_exact(2)) {
        let pair_str = std::str::from_utf8(pair).context("decode sha256 hex pair")?;
        *slot = u8::from_str_radix(pair_str, 16).context("decode sha256 hex byte")?;
    }
    Ok(out)
}

fn format_sha256_digest(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(7 + bytes.len() * 2);
    out.push_str("sha256:");
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn constant_time_hash_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

struct TempPathGuard {
    path: Option<PathBuf>,
}

impl TempPathGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempPathGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            drop(std::fs::remove_file(path));
        }
    }
}

pub(crate) async fn accept_peer_blob_connection(
    connection: iroh::endpoint::Connection,
    remote_id: EndpointId,
    store: Arc<dyn PeerBlobStore>,
    limits: PeerBlobLimits,
) -> Result<()> {
    let permits = Arc::new(Semaphore::new(MAX_CONCURRENT_BLOB_STREAMS));
    while let Ok((mut send, mut recv)) = connection.accept_bi().await {
        let Ok(permit) = Arc::clone(&permits).acquire_owned().await else {
            break;
        };
        let store = Arc::clone(&store);
        tokio::spawn(async move {
            let _permit = permit;
            match serve_blob_stream(&mut send, &mut recv, remote_id, store, limits).await {
                Ok(()) => drop(send.finish()),
                Err(_) => drop(send.reset(1u32.into())),
            }
        });
    }
    Ok(())
}

async fn serve_blob_stream(
    send: &mut iroh::endpoint::SendStream,
    recv: &mut iroh::endpoint::RecvStream,
    caller: EndpointId,
    store: Arc<dyn PeerBlobStore>,
    limits: PeerBlobLimits,
) -> Result<()> {
    let req: PeerBlobRequest =
        match tokio::time::timeout(BLOB_IDLE_TIMEOUT, read_header_frame(recv)).await {
            Ok(Ok(req)) => req,
            Ok(Err(_)) | Err(_) => {
                write_header_frame(
                    send,
                    &PeerBlobHeader::Refused {
                        reason: PeerBlobRefusal::Failed,
                    },
                )
                .await?;
                return Ok(());
            }
        };
    let cap = limits.cap_for(req.kind);
    let authorized =
        tokio::task::spawn_blocking(move || store.open_authorized_blob(caller, &req, limits))
            .await
            .unwrap_or(Err(PeerBlobRefusal::Failed));

    let blob = match authorized {
        Ok(blob) if blob.size_bytes <= cap => blob,
        Ok(_) => {
            write_header_frame(
                send,
                &PeerBlobHeader::Refused {
                    reason: PeerBlobRefusal::Oversize,
                },
            )
            .await?;
            return Ok(());
        }
        Err(reason) => {
            write_header_frame(send, &PeerBlobHeader::Refused { reason }).await?;
            return Ok(());
        }
    };

    write_header_frame(
        send,
        &PeerBlobHeader::Ok {
            size_bytes: blob.size_bytes,
        },
    )
    .await?;

    let mut file = tokio::fs::File::from_std(blob.file);
    let mut remaining = blob.size_bytes;
    let mut buf = vec![0u8; BLOB_CHUNK_BYTES];
    while remaining > 0 {
        let to_read = usize::try_from(remaining)
            .unwrap_or(BLOB_CHUNK_BYTES)
            .min(BLOB_CHUNK_BYTES);
        let dst = buf
            .get_mut(..to_read)
            .context("blob read buffer slice out of bounds")?;
        let n = file.read(dst).await?;
        ensure!(n > 0, "authorized blob file truncated during streaming");
        let chunk = buf
            .get(..n)
            .context("blob send buffer slice out of bounds")?;
        tokio::time::timeout(BLOB_IDLE_TIMEOUT, send.write_all(chunk))
            .await
            .context("peer blob write timed out")??;
        remaining = remaining.saturating_sub(n as u64);
    }
    Ok(())
}

pub(crate) async fn fetch_verified_blob_over_stream(
    send: &mut iroh::endpoint::SendStream,
    recv: &mut iroh::endpoint::RecvStream,
    req: &PeerBlobRequest,
    limits: PeerBlobLimits,
    dest_dir: &Path,
) -> Result<VerifiedBlob> {
    let expected_digest = parse_sha256_digest(&req.content_hash)?;
    let cap = limits.cap_for(req.kind);
    write_header_frame(send, req).await?;
    send.finish()?;

    let header: PeerBlobHeader = tokio::time::timeout(BLOB_IDLE_TIMEOUT, read_header_frame(recv))
        .await
        .context("peer blob response header timed out")??;
    let declared_size = match header {
        PeerBlobHeader::Ok { size_bytes } => size_bytes,
        PeerBlobHeader::Refused { reason } => {
            bail!("peer blob refused: {reason:?}");
        }
    };
    ensure!(
        declared_size <= cap,
        "peer blob size {declared_size} exceeds cap {cap} bytes"
    );

    tokio::fs::create_dir_all(dest_dir)
        .await
        .with_context(|| format!("create blob destination dir {}", dest_dir.display()))?;
    let temp_path = dest_dir.join(format!(".peer-blob-{}.tmp", uuid::Uuid::new_v4()));
    let mut temp_guard = TempPathGuard::new(temp_path.clone());
    let mut temp_file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .await
        .context("create temp file for peer blob")?;

    let mut hasher = Sha256::new();
    let mut received = 0u64;
    let mut buf = vec![0u8; BLOB_CHUNK_BYTES];

    loop {
        let read_res = tokio::time::timeout(BLOB_IDLE_TIMEOUT, recv.read(&mut buf))
            .await
            .context("peer blob stream read timed out")??;
        let Some(n) = read_res else {
            break;
        };
        if n == 0 {
            continue;
        }
        received = received
            .checked_add(n as u64)
            .context("peer blob byte count overflow")?;
        ensure!(
            received <= cap && received <= declared_size,
            "peer blob stream exceeded declared/capped size ({received} > {declared_size}, cap {cap})"
        );
        let chunk = buf
            .get(..n)
            .context("peer blob chunk slice out of bounds")?;
        hasher.update(chunk);
        temp_file
            .write_all(chunk)
            .await
            .context("write verified peer blob chunk")?;
    }
    ensure!(
        received == declared_size,
        "peer blob stream truncated ({received} != {declared_size} bytes)"
    );
    let actual_digest = hasher.finalize();
    ensure!(
        bool::from(actual_digest.as_slice().ct_eq(&expected_digest)),
        "peer blob content hash mismatch: expected {}, got {}",
        req.content_hash,
        format_sha256_digest(actual_digest.as_slice())
    );
    temp_file
        .flush()
        .await
        .context("flush verified peer blob")?;
    drop(temp_file);

    let final_name = format!(
        "{}.blob",
        req.content_hash
            .strip_prefix("sha256:")
            .unwrap_or(&req.content_hash)
    );
    let final_path = dest_dir.join(final_name);
    tokio::fs::rename(&temp_path, &final_path)
        .await
        .with_context(|| format!("persist verified peer blob to {}", final_path.display()))?;
    temp_guard.disarm();

    Ok(VerifiedBlob {
        path: final_path,
        size_bytes: received,
        content_hash: req.content_hash.clone(),
    })
}

async fn write_header_frame<T: Serialize>(
    send: &mut iroh::endpoint::SendStream,
    msg: &T,
) -> Result<()> {
    let payload = serde_json::to_vec(msg).context("encode peer blob header")?;
    ensure!(
        payload.len() <= MAX_BLOB_HEADER_BYTES,
        "peer blob header exceeds {MAX_BLOB_HEADER_BYTES} bytes"
    );
    let len = u32::try_from(payload.len()).context("peer blob header length overflow")?;
    tokio::time::timeout(BLOB_IDLE_TIMEOUT, async {
        send.write_all(&len.to_be_bytes()).await?;
        send.write_all(&payload).await?;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("peer blob header write timed out")??;
    Ok(())
}

async fn read_header_frame<T: DeserializeOwned>(
    recv: &mut iroh::endpoint::RecvStream,
) -> Result<T> {
    let mut len_buf = [0u8; 4];
    recv.read_exact(&mut len_buf).await?;
    let len = usize::try_from(u32::from_be_bytes(len_buf)).context("peer blob header length")?;
    ensure!(
        len <= MAX_BLOB_HEADER_BYTES,
        "incoming peer blob header exceeds {MAX_BLOB_HEADER_BYTES} bytes"
    );
    let mut payload = vec![0u8; len];
    recv.read_exact(&mut payload).await?;
    serde_json::from_slice(&payload).context("decode peer blob header")
}
