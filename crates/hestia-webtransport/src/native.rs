//! Native Quinn endpoints for the paired WebTransport status service.

use std::error::Error;
use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use hestia_crypto::ClientIdentity;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{Endpoint, Incoming};
use rustls::client::danger::HandshakeSignatureValid;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{CertificateError, DigitallySignedStruct, DistinguishedName, SignatureScheme};
use tokio::task::JoinSet;
use tokio::time::timeout;
use web_transport::quinn::{self as transport, http::StatusCode};
use web_transport::{Client, Session};

use crate::serve_status;

pub const CONTROL_PATH: &str = "/hestia/control";
const DEADLINE: Duration = Duration::from_secs(10);
const CLOSE_GRACE: Duration = Duration::from_secs(2);
const MAX_SESSIONS: usize = 16;

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;
type PairingCheck = dyn Fn(&[u8], Option<SocketAddr>) -> bool + Send + Sync;

pub fn paired_client(local: SocketAddr, identity: &ClientIdentity, host_pin: &[u8]) -> Result<Client> {
    let mut tls = (*hestia_nvhttp::tls::client_config(identity, host_pin)?).clone();
    tls.alpn_protocols = vec![transport::ALPN.as_bytes().to_vec()];
    let config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    Ok(transport::Client::new(Endpoint::client(local)?, config).into())
}

struct LiveClientVerifier {
    provider: Arc<CryptoProvider>,
    authorize: Arc<PairingCheck>,
}

impl fmt::Debug for LiveClientVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LiveClientVerifier")
    }
}

impl ClientCertVerifier for LiveClientVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, rustls::Error> {
        if !(self.authorize)(end_entity.as_ref(), None) {
            return Err(CertificateError::ApplicationVerificationFailure.into());
        }
        // The registry pins the leaf. Rustls still validates the certificate and
        // the handshake signature. Recheck the exact leaf and route at dispatch.
        let mut roots = rustls::RootCertStore::empty();
        roots.add(end_entity.clone().into_owned())?;
        WebPkiClientVerifier::builder_with_provider(Arc::new(roots), self.provider.clone())
            .build()
            .map_err(|_| CertificateError::ApplicationVerificationFailure)?
            .verify_client_cert(end_entity, intermediates, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, signed, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, signed, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// A bound endpoint for the read-only native control service.
pub struct Listener {
    endpoint: Endpoint,
    authorize: Arc<PairingCheck>,
}

impl Listener {
    /// The callback consults the current pairing registry. A missing peer
    /// address requests a certificate-only lookup during the TLS handshake.
    /// It can run before the peer proves key possession. With a peer address,
    /// also enforce the authenticated client's current network policy.
    pub fn bind(
        local: SocketAddr,
        certificate: Vec<CertificateDer<'static>>,
        private_key: PrivateKeyDer<'static>,
        authorize: impl Fn(&[u8], Option<SocketAddr>) -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        let authorize: Arc<PairingCheck> = Arc::new(authorize);
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = LiveClientVerifier {
            provider: provider.clone(),
            authorize: authorize.clone(),
        };
        let mut tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(Arc::new(verifier))
            .with_single_cert(certificate, private_key)?;
        tls.alpn_protocols = vec![transport::ALPN.as_bytes().to_vec()];
        tls.send_tls13_tickets = 0;
        let config = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
        let endpoint = if local.is_ipv6() && local.ip().is_unspecified() {
            // Hermes uses the IPv6 wildcard for its dual-stack mode. Enable
            // mapped IPv4 explicitly so it also works with bindv6only set.
            let socket = socket2::Socket::new(socket2::Domain::IPV6, socket2::Type::DGRAM, None)?;
            socket.set_only_v6(false)?;
            socket.set_nonblocking(true)?;
            socket.bind(&local.into())?;
            Endpoint::new(
                quinn::EndpointConfig::default(),
                Some(config),
                socket.into(),
                Arc::new(quinn::TokioRuntime),
            )?
        } else {
            Endpoint::server(config, local)?
        };
        Ok(Self { endpoint, authorize })
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    /// Run on the host runtime until shutdown. Handshakes count toward the
    /// session limit and both negotiation and individual reads have deadlines.
    pub async fn run(self, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        let mut sessions = JoinSet::new();
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = sessions.join_next(), if !sessions.is_empty() => {}
                incoming = self.endpoint.accept() => {
                    let Some(incoming) = incoming else { break };
                    if sessions.len() >= MAX_SESSIONS {
                        incoming.refuse();
                        continue;
                    }
                    let authorize = self.authorize.clone();
                    sessions.spawn(async move {
                        let _ = run_session(incoming, authorize).await;
                    });
                }
            }
        }
        self.endpoint.close(0u32.into(), b"listener stopped");
        sessions.shutdown().await;
        let _ = timeout(CLOSE_GRACE, self.endpoint.wait_idle()).await;
    }
}

async fn run_session(incoming: Incoming, authorize: Arc<PairingCheck>) -> Result<()> {
    let negotiate = async {
        let conn = incoming.await?;
        Ok::<_, Box<dyn Error + Send + Sync>>(transport::Request::accept(conn).await?)
    };
    let request = timeout(DEADLINE, negotiate).await??;
    let connection = request.conn().clone();
    let certificates = connection
        .peer_identity()
        .and_then(|identity| identity.downcast::<Vec<CertificateDer<'static>>>().ok())
        .ok_or("missing peer certificate")?;
    let certificate = certificates.first().ok_or("empty peer certificate chain")?;
    let authorized = || authorize(certificate.as_ref(), Some(connection.remote_address()));
    if !authorized() {
        timeout(DEADLINE, request.reject(StatusCode::FORBIDDEN)).await??;
        return Ok(());
    }
    if request.url.path() != CONTROL_PATH {
        timeout(DEADLINE, request.reject(StatusCode::NOT_FOUND)).await??;
        return Ok(());
    }
    let session = Session::from(timeout(DEADLINE, request.ok()).await??);
    while let Ok(Ok(())) = timeout(DEADLINE, serve_status(&session, authorized)).await {}
    session.close(0, "status session ended");
    Ok(())
}
