//! Connects a runner and exchanges commands and sequenced telemetry.
//! Negotiates the handshake and replays retained events through acknowledged sequences.

use super::{
    build_client_config, ensure, read_frame, write_frame, Arc, AtomicBool, Context, Duration,
    Endpoint, Hello, ManagerCommandV1, ManagerMsg, ManagerTelemetryAckV1, Ordering, Result,
    RunnerEventLog, RunnerEventV1, RunnerMsg, RunnerTelemetryBatchV1, SequencedTelemetryV1,
    SocketAddr, Welcome, PROTOCOL_VERSION,
};

/// Outbound QUIC client run by a managed runner to connect to a [`super::QuicRunnerHub`].
pub struct QuicRunnerClient {
    endpoint: Endpoint,
    connection: noq::Connection,
}

impl QuicRunnerClient {
    /// Connect to a manager at `manager_addr`, complete the [`Hello`] → [`Welcome`] handshake,
    /// and return the active client together with the manager's [`Welcome`].
    pub async fn connect(
        manager_addr: SocketAddr,
        hello: Hello,
        expected_cert_sha256: Option<[u8; 32]>,
    ) -> Result<(Self, Welcome)> {
        let bind_addr: SocketAddr = if manager_addr.is_ipv4() {
            "0.0.0.0:0".parse()?
        } else {
            "[::]:0".parse()?
        };
        let endpoint = Endpoint::client(bind_addr)?;
        endpoint.set_default_client_config(build_client_config(expected_cert_sha256)?);
        let connection = endpoint
            .connect(manager_addr, "wrq-manager")?
            .await
            .with_context(|| format!("connect QUIC runner client to {manager_addr}"))?;

        let (mut send, mut recv) = connection.open_bi().await?;
        write_frame(&mut send, &hello).await?;
        send.finish()?;
        let welcome: Welcome = read_frame(&mut recv).await?;
        ensure!(
            welcome.protocol_version == PROTOCOL_VERSION,
            "unsupported manager protocol version {}",
            welcome.protocol_version
        );
        Ok((
            Self {
                endpoint,
                connection,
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
                let frame = read_frame::<ManagerMsg>(&mut recv).await;
                let reply = dispatch_manager_msg(frame, handler).await;
                if write_frame(&mut send, &reply).await.is_ok() {
                    let _ = send.finish();
                }
            });
        }
        Ok(())
    }

    /// Push a batch of sequenced telemetry events to the manager and return its acknowledged `seq`.
    pub async fn push_telemetry(&self, events: Vec<SequencedTelemetryV1>) -> Result<u64> {
        let (mut send, mut recv) = self.connection.open_bi().await?;
        write_frame(&mut send, &RunnerTelemetryBatchV1 { events }).await?;
        send.finish()?;
        let ack: ManagerTelemetryAckV1 = read_frame(&mut recv).await?;
        Ok(ack.ack_seq)
    }

    /// Replay buffered events with `seq > after_seq` from `log`, push them to the manager, and
    /// prune acknowledged rows from the local SQLite ring buffer.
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

    /// Close the connection to the manager cleanly.
    pub fn close(&self) {
        self.connection.close(0u32.into(), b"runner shutdown");
        self.endpoint.close(0u32.into(), b"runner shutdown");
    }
}

pub(crate) async fn dispatch_manager_msg<F>(frame: Result<ManagerMsg>, handler: Arc<F>) -> RunnerMsg
where
    F: Fn(Vec<u8>) -> Result<Vec<u8>> + Send + Sync + 'static,
{
    match frame {
        Ok(ManagerMsg::V1(ManagerCommandV1::Ping(nonce))) => {
            RunnerMsg::V1(RunnerEventV1::Pong(nonce))
        }
        Ok(ManagerMsg::V1(ManagerCommandV1::Exec(bytes))) => {
            match tokio::task::spawn_blocking(move || handler(bytes))
                .await
                .map_err(anyhow::Error::from)
                .and_then(|res| res)
            {
                Ok(reply_bytes) => RunnerMsg::V1(RunnerEventV1::ExecReply(reply_bytes)),
                Err(error) => RunnerMsg::V1(RunnerEventV1::Error(format!("{error:#}"))),
            }
        }
        Err(error) => RunnerMsg::V1(RunnerEventV1::Error(format!("{error:#}"))),
    }
}
