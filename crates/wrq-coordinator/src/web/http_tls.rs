//! HTTP agents that load the system trust store only on the first TLS connection.
use std::{
    fmt,
    io::{self, Read, Write},
    net::TcpStream,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use ureq::{ReadWrite, TlsConnector};

static CONFIG: OnceLock<(Arc<rustls::ClientConfig>, Duration)> = OnceLock::new();
#[cfg(test)]
static LOADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(crate) fn tls_config() -> &'static (Arc<rustls::ClientConfig>, Duration) {
    CONFIG.get_or_init(|| {
        let start = Instant::now();
        let roots = crate::http_tls_cache::load_roots(
            crate::http_tls_cache::cache_path().as_deref(),
            || {
                #[cfg(test)]
                LOADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut roots = rustls::RootCertStore::empty();
                let certificates = rustls_native_certs::load_native_certs().unwrap_or_default();
                roots.add_parsable_certificates(certificates);
                roots
            },
        );
        let config = rustls::ClientConfig::builder_with_provider(
            rustls::crypto::ring::default_provider().into(),
        )
        .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
        .expect("ring supports TLS 1.2 and 1.3")
        .with_root_certificates(roots)
        .with_no_client_auth();
        (Arc::new(config), start.elapsed())
    })
}

/// Time spent initializing the system trust store, or zero if not yet loaded.
#[must_use]
pub fn trust_store_time() -> Duration {
    CONFIG
        .get()
        .map_or(Duration::ZERO, |(_, duration)| *duration)
}

#[cfg(test)]
pub(crate) fn store_loads() -> usize {
    LOADS.load(std::sync::atomic::Ordering::SeqCst)
}

pub(crate) struct TlsStream(
    pub(crate) rustls::StreamOwned<rustls::ClientConnection, Box<dyn ReadWrite>>,
);
impl fmt::Debug for TlsStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TlsStream")
    }
}
impl ReadWrite for TlsStream {
    fn socket(&self) -> Option<&TcpStream> {
        self.0.get_ref().socket()
    }
}
impl Read for TlsStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}
impl Write for TlsStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0.write(buffer)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
struct LazyTls;
impl TlsConnector for LazyTls {
    fn connect(
        &self,
        name: &str,
        mut io: Box<dyn ReadWrite>,
    ) -> Result<Box<dyn ReadWrite>, ureq::Error> {
        let name = name
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(name);
        let name = rustls::pki_types::ServerName::try_from(name.to_owned())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let mut session = rustls::ClientConnection::new(tls_config().0.clone(), name)
            .map_err(io::Error::other)?;
        session.complete_io(&mut io)?;
        Ok(Box::new(TlsStream(rustls::StreamOwned::new(session, io))))
    }
}

/// Build an HTTP agent that consults the system trust store only for TLS connections.
#[must_use]
pub fn agent_builder() -> ureq::AgentBuilder {
    ureq::AgentBuilder::new().tls_connector(Arc::new(LazyTls))
}
