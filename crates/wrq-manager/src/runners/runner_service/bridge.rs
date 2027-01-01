//! Connects standalone runner sockets to outbound QUIC or iroh sessions.
//! Reconnects, replays telemetry and forwards manager commands to the local socket.

use super::{
    ensure, Arc, Context, Duration, Path, QuicRunnerOptions, Result, Shutdown, UnixStream, Write,
};
use crate::runner_events::{RunnerEventLog, TelemetryPayloadV1};
use crate::runner_quic::{load, CAP_INVENTORY};
use tokio::sync::watch;

pub(crate) fn run_quic_bridge(
    sock_path: &Path,
    host: &str,
    opts: &QuicRunnerOptions,
    stop: tokio::sync::oneshot::Receiver<()>,
    event_log: RunnerEventLog,
    samples: Option<load::Samples>,
    changes: watch::Receiver<()>,
) {
    wrq_runner::io_runtime().block_on(async {
        tokio::select! {
            biased;
            _ = stop => {}
            () = sessions(sock_path, host, opts, event_log, samples, changes) => {}
        }
    });
}

async fn sessions(
    sock_path: &Path,
    host: &str,
    opts: &QuicRunnerOptions,
    mut event_log: RunnerEventLog,
    mut samples: Option<load::Samples>,
    mut changes: watch::Receiver<()>,
) {
    let mut backoff = Duration::from_millis(500);
    loop {
        if !sock_path.exists() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        let host_config_json = opts
            .host_config
            .as_ref()
            .and_then(|cfg| serde_json::to_vec(cfg).ok());
        let hello = crate::runner_quic::Hello {
            protocol_version: crate::runner_quic::PROTOCOL_VERSION,
            capabilities: crate::runner_quic::CAP_EXEC_V1
                | crate::runner_quic::CAP_TELEMETRY_V1
                | CAP_INVENTORY
                | if samples.is_some() { load::CAP_LOAD } else { 0 },
            host: host.to_owned(),
            instance: host.to_owned(),
            runner_version: crate::switch::running_version(),
            auth_token: opts.auth_token.clone(),
            host_config_json,
            platform: opts.platform.clone(),
            kinds: opts.kinds.clone(),
            enrollment_credential: opts
                .iroh
                .as_ref()
                .and_then(|iroh| iroh.enrollment_credential.clone()),
        };
        match connect_bridge_client(opts, hello).await {
            Ok((mut client, welcome, target_desc)) => {
                backoff = Duration::from_millis(500);
                eprintln!(
                    "wrq: connected to manager `{}` at {target_desc}",
                    welcome.manager_id
                );
                replay_runner_heartbeat(&mut event_log, &client, welcome.ack_event_seq).await;
                let sock = sock_path.to_path_buf();
                let handler = Arc::new(move |bytes: Vec<u8>| forward_to_runner_sock(&sock, &bytes));
                let stream = match &mut client {
                    BridgeClient::Noq(c) => c.load.take(),
                    BridgeClient::Iroh(c) => c.load.take(),
                };
                let load = async {
                    if let Some((stream, samples)) = stream.zip(samples.as_mut()) {
                        load::publish(stream, samples).await
                    } else {
                        std::future::pending().await
                    }
                };
                tokio::select! {
                    _ = client.serve_loop(handler) => {}
                    _ = load => {}
                    _ = client.notify_inventory(&mut changes), if welcome.capabilities & CAP_INVENTORY != 0 => {}
                }
            }
            Err((error, target_desc)) => {
                eprintln!(
                    "wrq: manager connect to {target_desc} failed: {error:#}; retrying in {}ms",
                    backoff.as_millis()
                );
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(5));
            }
        }
    }
}

enum BridgeClient {
    Noq(crate::runner_quic::QuicRunnerClient),
    Iroh(crate::runner_iroh::IrohRunnerClient),
}

impl BridgeClient {
    async fn notify_inventory(&self, changes: &mut watch::Receiver<()>) -> Result<()> {
        let mut send = match self {
            Self::Noq(client) => client.connection.open_uni().await?,
            Self::Iroh(client) => client.connection.open_uni().await?,
        };
        loop {
            changes.changed().await?;
            send.write_all(&[1]).await?;
        }
    }

    async fn replay_and_ack(&self, log: &mut RunnerEventLog, after_seq: u64) -> Result<u64> {
        match self {
            Self::Noq(client) => client.replay_and_ack(log, after_seq).await,
            Self::Iroh(client) => client.replay_and_ack(log, after_seq).await,
        }
    }

    async fn serve_loop<F>(&self, handler: Arc<F>) -> Result<()>
    where
        F: Fn(Vec<u8>) -> Result<Vec<u8>> + Send + Sync + 'static,
    {
        match self {
            Self::Noq(client) => client.serve_loop(handler).await,
            Self::Iroh(client) => client.serve_loop(handler).await,
        }
    }
}

impl Drop for BridgeClient {
    fn drop(&mut self) {
        match self {
            Self::Noq(client) => client.close(),
            Self::Iroh(client) => client.close(),
        }
    }
}

async fn connect_bridge_client(
    opts: &QuicRunnerOptions,
    hello: crate::runner_quic::Hello,
) -> std::result::Result<(BridgeClient, crate::runner_quic::Welcome, String), (anyhow::Error, String)>
{
    if let Some(iroh) = &opts.iroh {
        let target = format!("iroh {}", iroh.manager_addr.id);
        match crate::runner_iroh::IrohRunnerClient::connect(
            iroh.secret_key.clone(),
            iroh.relay.clone(),
            iroh.manager_addr.clone(),
            hello,
        )
        .await
        {
            Ok((client, welcome)) => Ok((BridgeClient::Iroh(client), welcome, target)),
            Err(error) => Err((error, target)),
        }
    } else if let Some(addr) = opts.manager_addr {
        let target = format!("{addr} over QUIC");
        match crate::runner_quic::QuicRunnerClient::connect(addr, hello, opts.expected_cert_sha256)
            .await
        {
            Ok((client, welcome)) => Ok((BridgeClient::Noq(client), welcome, target)),
            Err(error) => Err((error, target)),
        }
    } else {
        Err((
            anyhow::anyhow!("runner options missing both manager_addr and iroh"),
            "<unconfigured>".to_owned(),
        ))
    }
}

async fn replay_runner_heartbeat(
    event_log: &mut RunnerEventLog,
    client: &BridgeClient,
    ack_event_seq: u64,
) {
    let ts_ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis()),
    )
    .unwrap_or(u64::MAX);
    let _recorded = event_log.append(
        ts_ms,
        &TelemetryPayloadV1::Heartbeat {
            active_attempts: 0,
            load_general_tenths: 0,
            load_lent_tenths: 0,
        },
    );
    let _acknowledged = client.replay_and_ack(event_log, ack_event_seq).await;
}

pub(crate) fn forward_to_runner_sock(sock_path: &Path, request_bytes: &[u8]) -> Result<Vec<u8>> {
    use std::io::Read as _;
    #[derive(serde::Deserialize)]
    struct VerbHeader {
        verb: String,
    }
    ensure!(
        !request_bytes.contains(&b'\n') && !request_bytes.contains(&b'\r'),
        "runner request body must be a single line"
    );
    let header: VerbHeader = serde_json::from_slice(request_bytes)
        .context("decode runner verb for local socket forward")?;
    ensure!(
        !header.verb.is_empty()
            && header.verb.len() < 128
            && !header.verb.bytes().any(|b| b.is_ascii_control()),
        "invalid runner verb header"
    );
    let mut stream = UnixStream::connect(sock_path)
        .with_context(|| format!("connect local runner socket {}", sock_path.display()))?;
    stream.write_all(header.verb.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.write_all(request_bytes)?;
    stream.write_all(b"\n")?;
    stream.shutdown(Shutdown::Write)?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply)?;
    Ok(reply)
}
