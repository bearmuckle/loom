use super::*;

/// Server-side TLS material for the remote WebSocket listener.
///
/// Both PEM documents are needed to serve `wss://`: the certificate chain
/// presented to clients and the private key that matches its leaf.
#[derive(Clone)]
pub struct ServerTlsConfig {
    pub(super) certificate_pem: Vec<u8>,
    pub(super) private_key_pem: Vec<u8>,
}

impl fmt::Debug for ServerTlsConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServerTlsConfig")
            .field("certificate_pem_bytes", &self.certificate_pem.len())
            .field("private_key_pem", &"<redacted>")
            .finish()
    }
}

impl ServerTlsConfig {
    /// Builds TLS material from in-memory PEM documents.
    pub fn from_pem(
        certificate_pem: impl Into<Vec<u8>>,
        private_key_pem: impl Into<Vec<u8>>,
    ) -> Self {
        Self {
            certificate_pem: certificate_pem.into(),
            private_key_pem: private_key_pem.into(),
        }
    }

    /// Reads the certificate chain and private key from PEM files.
    pub fn from_pem_files(
        certificate: impl AsRef<Path>,
        private_key: impl AsRef<Path>,
    ) -> Result<Self> {
        let certificate = certificate.as_ref();
        let private_key = private_key.as_ref();
        let certificate_pem = fs::read(certificate).map_err(|error| {
            LoomError::invalid_request(format!(
                "could not read the TLS certificate file '{}': {error}",
                certificate.display()
            ))
        })?;
        let private_key_pem = fs::read(private_key).map_err(|error| {
            LoomError::invalid_request(format!(
                "could not read the TLS private key file '{}': {error}",
                private_key.display()
            ))
        })?;
        Ok(Self::from_pem(certificate_pem, private_key_pem))
    }

    /// Builds the rustls server configuration this listener serves with.
    pub(super) fn server_config(&self) -> Result<Arc<rustls::ServerConfig>> {
        use rustls::pki_types::pem::{Error as PemError, PemObject};
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};

        let certificates = CertificateDer::pem_slice_iter(&self.certificate_pem)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| {
                LoomError::invalid_request(format!(
                    "could not parse the TLS certificate PEM: {error}"
                ))
            })?;
        if certificates.is_empty() {
            return Err(LoomError::invalid_request(
                "the TLS certificate PEM contains no certificates",
            ));
        }
        let private_key =
            PrivateKeyDer::from_pem_slice(&self.private_key_pem).map_err(|error| match error {
                PemError::NoItemsFound => {
                    LoomError::invalid_request("the TLS private key PEM contains no private key")
                }
                error => LoomError::invalid_request(format!(
                    "could not parse the TLS private key PEM: {error}"
                )),
            })?;
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|error| {
            LoomError::invalid_request(format!(
                "the TLS protocol versions are unsupported: {error}"
            ))
        })?
        .with_no_client_auth()
        .with_single_cert(certificates, private_key)
        .map_err(|error| {
            LoomError::invalid_request(format!(
                "the TLS certificate and private key cannot be used together: {error}"
            ))
        })?;
        Ok(Arc::new(config))
    }
}

/// Maximum number of concurrent in-flight TLS handshakes accepted off the
/// listening socket before additional sockets are dropped for backpressure.
const MAX_CONCURRENT_TLS_HANDSHAKES: usize = 64;

/// A listening socket that completes TLS handshakes concurrently off the
/// accept loop, so a single stalled TCP peer cannot block `/health` probes or
/// other incoming `wss://` clients.
pub(super) struct TlsListener {
    pub(super) listener: TcpListener,
    pub(super) acceptor: TlsAcceptor,
    handshake_permits: Arc<tokio::sync::Semaphore>,
    ready_tx: tokio::sync::mpsc::Sender<(tokio_rustls::server::TlsStream<TcpStream>, SocketAddr)>,
    ready_rx: tokio::sync::mpsc::Receiver<(tokio_rustls::server::TlsStream<TcpStream>, SocketAddr)>,
}

impl TlsListener {
    pub(super) fn new(listener: TcpListener, acceptor: TlsAcceptor) -> Self {
        let (ready_tx, ready_rx) = tokio::sync::mpsc::channel(MAX_CONCURRENT_TLS_HANDSHAKES);
        Self {
            listener,
            acceptor,
            handshake_permits: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_TLS_HANDSHAKES)),
            ready_tx,
            ready_rx,
        }
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = tokio_rustls::server::TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            tokio::select! {
                biased;
                Some(ready) = self.ready_rx.recv() => {
                    return ready;
                }
                accepted = self.listener.accept() => {
                    let (stream, address) = match accepted {
                        Ok(accepted) => accepted,
                        Err(error) => {
                            log::warn!("TLS listener could not accept a connection: {error}");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            continue;
                        }
                    };
                    let Ok(permit) = Arc::clone(&self.handshake_permits).try_acquire_owned() else {
                        log::warn!(
                            "dropping TLS connection from {address}: {MAX_CONCURRENT_TLS_HANDSHAKES} handshakes already in flight"
                        );
                        continue;
                    };
                    let acceptor = self.acceptor.clone();
                    let ready_tx = self.ready_tx.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        // A client that never finishes the handshake is timed out
                        // inside its own task without holding the accept loop.
                        match timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                            Ok(Ok(tls_stream)) => {
                                let _ = ready_tx.send((tls_stream, address)).await;
                            }
                            Ok(Err(error)) => {
                                log::warn!("TLS handshake with {address} failed: {error}");
                            }
                            Err(_) => {
                                log::warn!("TLS handshake with {address} timed out");
                            }
                        }
                    });
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

/// Builds a rustls client configuration that trusts the OS roots and, in
/// addition, every certificate in `ca_pem`.
///
/// The supplied CA is added to the OS roots rather than replacing them, so
/// trusting a private CA never widens trust to unrelated certificates that the
/// OS already rejects.
pub(super) fn client_tls_config(ca_pem: &[u8]) -> Result<Arc<rustls::ClientConfig>> {
    let mut roots = rustls::RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    if !native.errors.is_empty() {
        log::warn!(
            "could not load every OS root certificate: {:?}",
            native.errors
        );
    }
    let (native_added, native_ignored) = roots.add_parsable_certificates(native.certs);
    log::debug!("trusting {native_added} OS root certificate(s); ignored {native_ignored}");
    let certificates =
        <rustls::pki_types::CertificateDer<'static> as rustls::pki_types::pem::PemObject>::pem_slice_iter(
            ca_pem,
        )
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|error| {
            LoomError::invalid_request(format!("could not parse the TLS CA PEM: {error}"))
        })?;
    if certificates.is_empty() {
        return Err(LoomError::invalid_request(
            "the TLS CA PEM contains no certificates",
        ));
    }
    let (ca_added, _) = roots.add_parsable_certificates(certificates);
    if ca_added == 0 {
        return Err(LoomError::invalid_request(
            "the TLS CA PEM contains no usable certificates",
        ));
    }
    let builder = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|error| {
        LoomError::invalid_request(format!(
            "the TLS protocol versions are unsupported: {error}"
        ))
    })?;
    Ok(Arc::new(
        builder.with_root_certificates(roots).with_no_client_auth(),
    ))
}
