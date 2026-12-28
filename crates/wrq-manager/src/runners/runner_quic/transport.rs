//! Frames QUIC messages and constructs transport and certificate configuration.
//! Bounds postcard frames and configures TLS identity verification and keepalive.

use super::{
    ensure, verify_tls13_signature, Arc, CertificateDer, ClientConfig, ConstantTimeEq, Context,
    DeserializeOwned, Digest, DigitallySignedStruct, HandshakeSignatureValid, PrivateKeyDer,
    PrivatePkcs8KeyDer, Result, Serialize, ServerCertVerified, ServerCertVerifier, ServerConfig,
    ServerName, Sha256, SignatureScheme, TlsError, TransportConfig, UnixTime, ALPN, IDLE_TIMEOUT,
    KEEP_ALIVE, MAX_FRAME_BYTES,
};

pub(super) async fn write_frame<T: Serialize>(send: &mut noq::SendStream, msg: &T) -> Result<()> {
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

pub(super) async fn read_frame<T: DeserializeOwned>(recv: &mut noq::RecvStream) -> Result<T> {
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

fn transport_config() -> Arc<TransportConfig> {
    let mut config = TransportConfig::default();
    if let Ok(idle) = IDLE_TIMEOUT.try_into() {
        config.max_idle_timeout(Some(idle));
    }
    config.keep_alive_interval(Some(KEEP_ALIVE));
    Arc::new(config)
}

pub(super) fn build_server_config(
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
) -> Result<ServerConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let quic_crypto = noq::crypto::rustls::QuicServerConfig::try_from(tls)?;
    let mut server = ServerConfig::with_crypto(Arc::new(quic_crypto));
    server.transport_config(transport_config());
    Ok(server)
}

pub(super) fn build_client_config(expected_cert_sha256: Option<[u8; 32]>) -> Result<ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(PinnedOrSelfSignedVerifier {
        expected_sha256: expected_cert_sha256,
        provider: Arc::clone(&provider),
    });
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let quic_crypto = noq::crypto::rustls::QuicClientConfig::try_from(tls)?;
    let mut client = ClientConfig::new(Arc::new(quic_crypto));
    client.transport_config(transport_config());
    Ok(client)
}

#[derive(Debug)]
pub(crate) struct PinnedOrSelfSignedVerifier {
    pub(crate) expected_sha256: Option<[u8; 32]>,
    pub(crate) provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinnedOrSelfSignedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, TlsError> {
        if let Some(expected) = self.expected_sha256 {
            let actual: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
            if !bool::from(actual.ct_eq(&expected)) {
                return Err(TlsError::InvalidCertificate(
                    rustls::CertificateError::ApplicationVerificationFailure,
                ));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        Err(TlsError::PeerIncompatible(
            rustls::PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Generate a self-signed Ed25519 X.509 v3 DER certificate and PKCS#8 v1 private key.
pub(crate) fn generate_ed25519_cert(
) -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>, [u8; 32])> {
    let secret = iroh_base::SecretKey::generate();
    let pub_bytes = secret.public().as_bytes().to_owned();
    let seed_bytes = secret.to_bytes();

    // Ed25519 AlgorithmIdentifier: SEQUENCE { OID 1.3.101.112 }
    let alg_id = der_seq(&[0x06, 0x03, 0x2b, 0x65, 0x70]);
    // Name: CN=wrq-manager
    let cn_attr = der_seq(
        &[
            &[0x06, 0x03, 0x55, 0x04, 0x03][..],
            &der_tlv(0x0c, b"wrq-manager"),
        ]
        .concat(),
    );
    let name = der_seq(&der_tlv(0x31, &cn_attr));
    // Validity: 2020-01-01T00:00:00Z .. 2050-01-01T00:00:00Z (GeneralizedTime)
    let validity = der_seq(
        &[
            der_tlv(0x18, b"20200101000000Z"),
            der_tlv(0x18, b"20500101000000Z"),
        ]
        .concat(),
    );
    let spki = der_seq(&[alg_id.clone(), der_bit_string(&pub_bytes)].concat());
    let tbs = der_seq(
        &[
            der_tlv(0xa0, &der_tlv(0x02, &[0x02])), // version = v3 (2)
            der_tlv(0x02, &[0x01]),                 // serialNumber = 1
            alg_id.clone(),
            name.clone(),
            validity,
            name,
            spki,
        ]
        .concat(),
    );
    let signature = secret.sign(&tbs).to_bytes();
    let cert_der = der_seq(&[tbs, alg_id.clone(), der_bit_string(&signature)].concat());
    let sha256: [u8; 32] = Sha256::digest(&cert_der).into();

    // PKCS#8 v1 PrivateKeyInfo for Ed25519: SEQUENCE { version=0, alg_id, OCTET STRING(OCTET STRING(seed)) }
    let inner_key = der_tlv(0x04, &seed_bytes);
    let pkcs8_der = der_seq(&[der_tlv(0x02, &[0x00]), alg_id, der_tlv(0x04, &inner_key)].concat());

    Ok((
        CertificateDer::from(cert_der),
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8_der)),
        sha256,
    ))
}

fn der_seq(body: &[u8]) -> Vec<u8> {
    der_tlv(0x30, body)
}

fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut content = Vec::with_capacity(bytes.len() + 1);
    content.push(0x00); // 0 unused bits
    content.extend_from_slice(bytes);
    der_tlv(0x03, &content)
}

pub(crate) fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 5);
    out.push(tag);
    if let Ok(len) = u8::try_from(body.len()) {
        if len >= 128 {
            out.push(0x81);
        }
        out.push(len);
    } else {
        let len = u16::try_from(body.len()).unwrap_or(u16::MAX);
        out.push(0x82);
        out.extend_from_slice(&len.to_be_bytes());
    }
    out.extend_from_slice(body);
    out
}
