//! Connects standalone runner sockets to outbound QUIC or iroh sessions.
//! Reconnects, replays telemetry and forwards manager commands to the local socket.

use super::{
    ensure, thread, Arc, AtomicBool, Context, Duration, Ordering, Path, QuicRunnerOptions, Result,
    Shutdown, UnixStream, Write,
};

pub(crate) fn run_quic_bridge(
    sock_path: &Path,
    host: &str,
    opts: &QuicRunnerOptions,
    stop: &Arc<AtomicBool>,
) {
    let runtime = wrq_runner::io_runtime();
    let mut backoff = Duration::from_millis(500);
    while !stop.load(Ordering::Relaxed) {
        if !sock_path.exists() {
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        let host_config_json = opts
            .host_config
            .as_ref()
            .and_then(|cfg| serde_json::to_vec(cfg).ok());
        let hello = crate::runner_quic::Hello {
            protocol_version: crate::runner_quic::PROTOCOL_VERSION,
            capabilities: crate::runner_quic::CAP_EXEC_V1 | crate::runner_quic::CAP_TELEMETRY_V1,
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
        let connected = connect_bridge_client(runtime, opts, hello);
        match connected {
            Ok((client, welcome, target_desc)) => {
                backoff = Duration::from_millis(500);
                eprintln!(
                    "wrq: connected to manager `{}` at {target_desc}",
                    welcome.manager_id
                );
                replay_runner_heartbeat(runtime, sock_path, &client, welcome.ack_event_seq);
                let sock = sock_path.to_path_buf();
                let handler = Arc::new(move |bytes: Vec<u8>| forward_to_runner_sock(&sock, &bytes));
                let _ = runtime.block_on(client.serve_loop(handler, Arc::clone(stop)));
                client.close();
            }
            Err((error, target_desc)) => {
                eprintln!(
                    "wrq: manager connect to {target_desc} failed: {error:#}; retrying in {}ms",
                    backoff.as_millis()
                );
                thread::sleep(backoff);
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
    async fn replay_and_ack(
        &self,
        log: &mut crate::runner_events::RunnerEventLog,
        after_seq: u64,
    ) -> Result<u64> {
        match self {
            Self::Noq(client) => client.replay_and_ack(log, after_seq).await,
            Self::Iroh(client) => client.replay_and_ack(log, after_seq).await,
        }
    }

    async fn serve_loop<F>(&self, handler: Arc<F>, stop: Arc<AtomicBool>) -> Result<()>
    where
        F: Fn(Vec<u8>) -> Result<Vec<u8>> + Send + Sync + 'static,
    {
        match self {
            Self::Noq(client) => client.serve_loop(handler, stop).await,
            Self::Iroh(client) => client.serve_loop(handler, stop).await,
        }
    }

    fn close(&self) {
        match self {
            Self::Noq(client) => client.close(),
            Self::Iroh(client) => client.close(),
        }
    }
}

fn connect_bridge_client(
    runtime: &tokio::runtime::Handle,
    opts: &QuicRunnerOptions,
    hello: crate::runner_quic::Hello,
) -> std::result::Result<(BridgeClient, crate::runner_quic::Welcome, String), (anyhow::Error, String)>
{
    if let Some(iroh) = &opts.iroh {
        let target = format!("iroh {}", iroh.manager_addr.id);
        match runtime.block_on(crate::runner_iroh::IrohRunnerClient::connect(
            iroh.secret_key.clone(),
            iroh.relay.clone(),
            iroh.manager_addr.clone(),
            hello,
        )) {
            Ok((client, welcome)) => Ok((BridgeClient::Iroh(client), welcome, target)),
            Err(error) => Err((error, target)),
        }
    } else if let Some(addr) = opts.manager_addr {
        let target = format!("{addr} over QUIC");
        match runtime.block_on(crate::runner_quic::QuicRunnerClient::connect(
            addr,
            hello,
            opts.expected_cert_sha256,
        )) {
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

fn replay_runner_heartbeat(
    runtime: &tokio::runtime::Handle,
    sock_path: &Path,
    client: &BridgeClient,
    ack_event_seq: u64,
) {
    if let Some(root) = sock_path.parent() {
        if let Ok(mut event_log) =
            crate::runner_events::RunnerEventLog::open(&root.join("runner-events.sqlite"))
        {
            let ts_ms = u64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis()),
            )
            .unwrap_or(u64::MAX);
            let _ = event_log.append(
                ts_ms,
                &crate::runner_events::TelemetryPayloadV1::Heartbeat {
                    active_attempts: 0,
                    load_general_tenths: 0,
                    load_lent_tenths: 0,
                },
            );
            let _ = runtime.block_on(client.replay_and_ack(&mut event_log, ack_event_seq));
        }
    }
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
