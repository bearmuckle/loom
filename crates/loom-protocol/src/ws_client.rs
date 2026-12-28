//! Shared native WebSocket client transport for Loom workers.
//!
//! Used by both `loom-local` (desktop client) and `loom-server` (`loom-cli`,
//! fleet peer enrollment, and integration tests) so TLS root loading, frame
//! size limits, wire subprotocol negotiation, empty-token pre-login upgrades,
//! and keepalive pings stay identical across every native client.

use std::{collections::VecDeque, fmt, fs, net::IpAddr, path::Path, sync::Arc, time::Duration};

use futures_util::{SinkExt, StreamExt};
use loom_core::{ErrorCode, LoomError, RequestId, Result};
use tokio::time::timeout;
use tokio_tungstenite::{
    Connector, MaybeTlsStream, connect_async_tls_with_config,
    tungstenite::{
        Error as TungsteniteError, Message as ClientMessage,
        client::IntoClientRequest,
        handshake::client::Request as HandshakeRequest,
        http::header::{AUTHORIZATION, SEC_WEBSOCKET_PROTOCOL},
    },
};

use crate::{
    ClientFrame, RequestEnvelope, ResponseEnvelope, ServerEventEnvelope, WIRE_SUBPROTOCOL,
    decode_event, decode_response, encode_client_frame, encode_request, frame_len,
};

/// The largest single WebSocket frame either side accepts by default (4 MiB).
pub const DEFAULT_MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// The flag that carries the frame-size limit, named in parse errors.
pub const MAX_FRAME_BYTES_FLAG: &str = "--max-frame-bytes";
/// Environment variable that sets the frame-size limit when the flag is absent.
pub const MAX_FRAME_BYTES_ENV: &str = "LOOM_MAX_FRAME_BYTES";
/// How long the socket may stay silent before the client checks that it is
/// still alive. Slightly longer than the server's 15 s heartbeat so healthy
/// connections are kept warm by server pings without redundant client pings.
const CLIENT_QUIET_BEFORE_PING: Duration = Duration::from_secs(20);
/// How long that check waits for any frame back. Generous enough to ride out
/// brief Tailscale DERP/direct path switches or mobile network handoffs.
const CLIENT_PING_DEADLINE: Duration = Duration::from_secs(20);
/// Most events buffered while a request is in flight.
const CLIENT_EVENT_BUFFER_CAPACITY: usize = 1024;

/// Whether this build's WebSocket transport can negotiate TLS (`wss://`).
pub const WEBSOCKET_TLS_SUPPORTED: bool = true;

/// Parses a frame-size limit in bytes.
///
/// `source` names the flag or environment variable the value came from, so an
/// operator is told which input to fix.
pub fn parse_max_frame_bytes(value: &str, source: &str) -> Result<usize> {
    let bytes = value.trim().parse::<usize>().map_err(|_| {
        LoomError::invalid_request(format!(
            "{source} must be a whole number of bytes such as 4194304; got '{value}'"
        ))
    })?;
    if bytes == 0 {
        return Err(LoomError::invalid_request(format!(
            "{source} must be greater than zero"
        )));
    }
    Ok(bytes)
}

/// Resolves the frame-size limit from an explicit flag and its environment
/// fallback, defaulting to [`DEFAULT_MAX_FRAME_BYTES`].
pub fn resolve_max_frame_bytes(flag: Option<&str>, env: Option<&str>) -> Result<usize> {
    match (flag, env) {
        (Some(value), _) => parse_max_frame_bytes(value, MAX_FRAME_BYTES_FLAG),
        (None, Some(value)) => parse_max_frame_bytes(value, MAX_FRAME_BYTES_ENV),
        (None, None) => Ok(DEFAULT_MAX_FRAME_BYTES),
    }
}

/// The diagnostic for a frame above the configured limit.
pub fn frame_too_large_error(
    context: &str,
    request_id: RequestId,
    received: usize,
    limit: usize,
) -> LoomError {
    LoomError::payload_too_large(format!(
        "{context} of {received} bytes for request {request_id} is above the configured frame \
         size limit of {limit} bytes"
    ))
}

/// Decides which request an inbound frame above the configured limit fails.
pub fn oversized_inbound_frame_action(frame: &[u8], request_id: RequestId) -> OversizedFrameAction {
    match decode_response(frame) {
        Ok(response) if response.request_id == request_id => {
            OversizedFrameAction::FailAwaitedRequest
        }
        Ok(_) | Err(_) => OversizedFrameAction::Drain,
    }
}

/// How an over-limit inbound frame is treated while a request is awaited.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OversizedFrameAction {
    /// Fail the awaited request with the payload-too-large diagnostic.
    FailAwaitedRequest,
    /// Drop the frame and keep waiting for the awaited response.
    Drain,
}

#[derive(Clone)]
pub struct WebSocketTransport {
    url: String,
    bearer_token: String,
    max_frame_bytes: usize,
    /// Rustls configuration that trusts the OS roots plus an operator-supplied
    /// CA. `None` uses the default OS trust roots.
    tls_client_config: Option<Arc<rustls::ClientConfig>>,
    /// Explicit opt-in that permits plaintext `ws://` to a non-loopback host.
    allow_insecure_remote: bool,
}

impl fmt::Debug for WebSocketTransport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebSocketTransport")
            .field("url", &self.url)
            .field("bearer_token", &"<redacted>")
            .field("max_frame_bytes", &self.max_frame_bytes)
            .field("ca_certificate", &self.tls_client_config.is_some())
            .field("allow_insecure_remote", &self.allow_insecure_remote)
            .finish()
    }
}

impl WebSocketTransport {
    pub fn new(url: impl Into<String>, bearer_token: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            bearer_token: bearer_token.into(),
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            tls_client_config: None,
            allow_insecure_remote: false,
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn max_frame_bytes(&self) -> usize {
        self.max_frame_bytes
    }

    pub fn with_max_frame_bytes(mut self, max_frame_bytes: usize) -> Result<Self> {
        if max_frame_bytes == 0 {
            return Err(LoomError::invalid_request(
                "WebSocket frame size must be greater than zero",
            ));
        }
        self.max_frame_bytes = max_frame_bytes;
        Ok(self)
    }

    /// Trusts the certificates in this PEM document in addition to the OS trust
    /// roots.
    pub fn with_ca_certificate_pem(mut self, certificate_pem: impl AsRef<[u8]>) -> Result<Self> {
        self.tls_client_config = Some(client_tls_config(certificate_pem.as_ref())?);
        Ok(self)
    }

    /// Trusts the certificates in this PEM file in addition to the OS trust
    /// roots.
    pub fn with_ca_certificate_file(self, certificate: impl AsRef<Path>) -> Result<Self> {
        let certificate = certificate.as_ref();
        let pem = fs::read(certificate).map_err(|error| {
            LoomError::invalid_request(format!(
                "could not read the TLS CA file '{}': {error}",
                certificate.display()
            ))
        })?;
        self.with_ca_certificate_pem(pem)
    }

    /// Allows plaintext `ws://` to a host that is not the local machine.
    pub fn with_insecure_remote_allowed(mut self, allow_insecure_remote: bool) -> Self {
        self.allow_insecure_remote = allow_insecure_remote;
        self
    }

    pub async fn connect(&self) -> Result<WebSocketConnection> {
        if let Some(host) = insecure_remote_host(&self.url) {
            let credential = if self.bearer_token.is_empty() {
                "the sign-in exchange"
            } else {
                "the worker access token"
            };
            if !self.allow_insecure_remote {
                return Err(LoomError::invalid_request(format!(
                    "refusing to send {credential} over plaintext ws:// to '{host}'; \
                     use wss:// with a trusted certificate, connect to a loopback worker, or \
                     pass --allow-insecure-remote to accept an unencrypted connection"
                )));
            }
            log::warn!(
                "connecting to '{host}' over plaintext ws:// because insecure remote access was \
                 explicitly allowed; {credential} and all protocol traffic are not protected in \
                 transit"
            );
        }
        let mut request = self.url.clone().into_client_request().map_err(|_| {
            LoomError::invalid_request(
                "invalid WebSocket URL; provide a valid ws:// or wss:// endpoint",
            )
        })?;
        apply_bearer_token(&mut request, &self.bearer_token)?;
        apply_wire_protocol(&mut request)?;
        let connector = self.tls_client_config.clone().map(Connector::Rustls);
        let secure_for_secrets = remote_url_is_secure_for_secrets(&self.url);
        let (socket, _) = connect_async_tls_with_config(request, None, true, connector)
            .await
            .map_err(websocket_connect_error)?;
        Ok(WebSocketConnection {
            socket,
            max_frame_bytes: self.max_frame_bytes,
            events: VecDeque::new(),
            secure_for_secrets,
            quiet_before_ping: CLIENT_QUIET_BEFORE_PING,
            ping_deadline: CLIENT_PING_DEADLINE,
        })
    }
}

pub struct WebSocketConnection {
    socket: tokio_tungstenite::WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    max_frame_bytes: usize,
    events: VecDeque<ServerEventEnvelope>,
    secure_for_secrets: bool,
    quiet_before_ping: Duration,
    ping_deadline: Duration,
}

impl WebSocketConnection {
    pub fn secure_for_secrets(&self) -> bool {
        self.secure_for_secrets
    }

    pub fn set_keepalive_timings(&mut self, quiet_before_ping: Duration, ping_deadline: Duration) {
        self.quiet_before_ping = quiet_before_ping;
        self.ping_deadline = ping_deadline;
    }

    pub fn into_parts(
        self,
    ) -> (
        tokio_tungstenite::WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
        usize,
        Duration,
        Duration,
    ) {
        (
            self.socket,
            self.max_frame_bytes,
            self.quiet_before_ping,
            self.ping_deadline,
        )
    }

    pub async fn request(&mut self, request: RequestEnvelope) -> Result<ResponseEnvelope> {
        let request_id = request.request_id;
        let bytes = encode_request(&request).map_err(|error| {
            LoomError::new(
                ErrorCode::MalformedPayload,
                format!("could not encode remote request: {error}"),
                false,
            )
        })?;
        if frame_len(&bytes) > self.max_frame_bytes {
            return Err(frame_too_large_error(
                "remote request",
                request_id,
                frame_len(&bytes),
                self.max_frame_bytes,
            ));
        }
        self.socket
            .send(ClientMessage::Binary(bytes.into()))
            .await
            .map_err(socket_error)?;
        loop {
            let Some(message) = self.next_frame().await? else {
                return Err(LoomError::new(
                    ErrorCode::RequestCancelled,
                    "remote server disconnected",
                    true,
                ));
            };
            match message.map_err(socket_error)? {
                ClientMessage::Text(_) => return Err(text_frame_error()),
                ClientMessage::Binary(bytes) => {
                    if frame_len(&bytes) > self.max_frame_bytes {
                        if let Some(error) = self.oversized_inbound_frame(&bytes, request_id) {
                            return Err(error);
                        }
                        continue;
                    }
                    if let Ok(response) = decode_response(&bytes) {
                        if response.request_id == request_id {
                            return Ok(response);
                        }
                        continue;
                    }
                    if let Ok(event) = decode_event(&bytes) {
                        self.buffer_event(event);
                        continue;
                    }
                    return Err(LoomError::malformed_payload(
                        "remote binary frame is not a Loom response or event",
                    ));
                }
                ClientMessage::Ping(payload) => {
                    self.socket
                        .send(ClientMessage::Pong(payload))
                        .await
                        .map_err(socket_error)?;
                }
                ClientMessage::Pong(_) => {}
                ClientMessage::Close(_) => {
                    return Err(LoomError::new(
                        ErrorCode::RequestCancelled,
                        "remote server closed the connection",
                        true,
                    ));
                }
                ClientMessage::Frame(_) => {}
            }
        }
    }

    async fn next_frame(
        &mut self,
    ) -> Result<Option<std::result::Result<ClientMessage, TungsteniteError>>> {
        if let Ok(next) = timeout(self.quiet_before_ping, self.socket.next()).await {
            return Ok(next);
        }
        let answered = timeout(self.ping_deadline, async {
            self.socket
                .send(ClientMessage::Ping(Vec::new().into()))
                .await
                .map_err(socket_error)?;
            Ok::<_, LoomError>(self.socket.next().await)
        })
        .await;
        answered.unwrap_or_else(|_| {
            Err(LoomError::new(
                ErrorCode::RequestCancelled,
                "the connection to the worker stopped responding",
                true,
            ))
        })
    }

    fn oversized_inbound_frame(&self, frame: &[u8], request_id: RequestId) -> Option<LoomError> {
        match oversized_inbound_frame_action(frame, request_id) {
            OversizedFrameAction::FailAwaitedRequest => Some(frame_too_large_error(
                "remote response",
                request_id,
                frame.len(),
                self.max_frame_bytes,
            )),
            OversizedFrameAction::Drain => {
                log::warn!(
                    "dropped a remote frame of {} bytes while waiting for request {request_id}: it \
                     is above the configured frame size limit of {} bytes and is not that \
                     request's response",
                    frame.len(),
                    self.max_frame_bytes
                );
                None
            }
        }
    }

    fn buffer_event(&mut self, event: ServerEventEnvelope) {
        let capacity = CLIENT_EVENT_BUFFER_CAPACITY;
        if self.events.len() >= capacity {
            let dropped = self.events.len() - capacity / 2;
            self.events.drain(..dropped);
            log::warn!(
                "dropped {dropped} buffered remote events: more than {capacity} events arrived \
                 while a request was in flight"
            );
        }
        self.events.push_back(event);
    }

    pub fn take_events(&mut self) -> Vec<ServerEventEnvelope> {
        self.events.drain(..).collect()
    }

    pub async fn cancel_request(&mut self, request_id: RequestId) -> Result<()> {
        let bytes = encode_client_frame(&ClientFrame::Cancel { request_id }).map_err(|error| {
            LoomError::new(
                ErrorCode::MalformedPayload,
                format!("could not encode remote cancellation: {error}"),
                false,
            )
        })?;
        self.socket
            .send(ClientMessage::Binary(bytes.into()))
            .await
            .map_err(socket_error)
    }

    pub async fn next_event(&mut self) -> Result<Option<ServerEventEnvelope>> {
        if let Some(event) = self.events.pop_front() {
            return Ok(Some(event));
        }
        loop {
            let Some(message) = self.socket.next().await else {
                return Ok(None);
            };
            match message.map_err(socket_error)? {
                ClientMessage::Text(_) => return Err(text_frame_error()),
                ClientMessage::Binary(bytes) => {
                    if let Ok(event) = decode_event(&bytes) {
                        return Ok(Some(event));
                    }
                    return Err(LoomError::malformed_payload(
                        "remote binary frame is not a Loom event",
                    ));
                }
                ClientMessage::Ping(payload) => {
                    self.socket
                        .send(ClientMessage::Pong(payload))
                        .await
                        .map_err(socket_error)?;
                }
                ClientMessage::Pong(_) => {}
                ClientMessage::Close(_) => return Ok(None),
                ClientMessage::Frame(_) => {}
            }
        }
    }

    pub async fn close(&mut self) -> Result<()> {
        self.socket
            .send(ClientMessage::Close(None))
            .await
            .map_err(socket_error)
    }
}

/// Adds the operator credential to a WebSocket handshake.
///
/// An empty token means the upgrade carries no credential at all (pre-login
/// connection).
pub fn apply_bearer_token(request: &mut HandshakeRequest, bearer_token: &str) -> Result<()> {
    if bearer_token.is_empty() {
        return Ok(());
    }
    let value = format!("Bearer {bearer_token}")
        .parse()
        .map_err(|_| LoomError::invalid_request("bearer token contains invalid characters"))?;
    request.headers_mut().insert(AUTHORIZATION, value);
    Ok(())
}

fn apply_wire_protocol(request: &mut HandshakeRequest) -> Result<()> {
    let value = WIRE_SUBPROTOCOL
        .parse()
        .map_err(|_| LoomError::invalid_request("invalid wire subprotocol"))?;
    request.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, value);
    Ok(())
}

pub fn socket_error(error: impl std::fmt::Display) -> LoomError {
    LoomError::new(
        ErrorCode::RequestCancelled,
        format!("WebSocket transport failed: {error}"),
        true,
    )
}

/// Builds a rustls client configuration that trusts the OS roots and, in
/// addition, every certificate in `ca_pem`.
pub fn client_tls_config(ca_pem: &[u8]) -> Result<Arc<rustls::ClientConfig>> {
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

/// The host of a plaintext `ws://` endpoint that is not the local machine.
pub fn insecure_remote_host(url: &str) -> Option<String> {
    let uri = url
        .parse::<tokio_tungstenite::tungstenite::http::Uri>()
        .ok()?;
    if !uri
        .scheme_str()
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("ws"))
    {
        return None;
    }
    let host = uri.host()?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
    {
        return None;
    }
    Some(host.to_owned())
}

/// Whether `url` is encrypted (`wss://`) or loopback (`ws://` to `localhost`,
/// `127.0.0.1`, `[::1]`, or another loopback IP).
pub fn remote_url_is_secure_for_secrets(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let is_wss = scheme.eq_ignore_ascii_case("wss");
    let is_ws = scheme.eq_ignore_ascii_case("ws");
    if !is_wss && !is_ws {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    if is_wss {
        return WEBSOCKET_TLS_SUPPORTED;
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((host, tail)) = bracketed.split_once(']') else {
            return false;
        };
        if !tail.is_empty() && !tail.starts_with(':') {
            return false;
        }
        host
    } else {
        authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host)
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

const TLS_FAILURE_MARKERS: [&str; 7] = [
    "invalid peer certificate",
    "certificate",
    "invalid dns name",
    "no certificates presented",
    "peer sent no certificates",
    "received fatal alert",
    "handshake failure",
];

fn refuses_wire_format(error: &TungsteniteError) -> bool {
    match error {
        TungsteniteError::Http(response) => response.status().as_u16() == 426,
        TungsteniteError::Protocol(
            tokio_tungstenite::tungstenite::error::ProtocolError::SecWebSocketSubProtocolError(_),
        ) => true,
        _ => false,
    }
}

pub fn text_frame_error() -> LoomError {
    LoomError::new(
        ErrorCode::UnsupportedProtocol,
        format!(
            "the worker sent a text frame; this client speaks the {WIRE_SUBPROTOCOL} wire format",
        ),
        false,
    )
}

pub fn websocket_connect_error(error: TungsteniteError) -> LoomError {
    if refuses_wire_format(&error) {
        return LoomError::new(
            ErrorCode::UnsupportedProtocol,
            format!(
                "the worker does not speak the {WIRE_SUBPROTOCOL} wire format; upgrade the older \
                 of the two",
            ),
            false,
        );
    }
    if matches!(
        error,
        TungsteniteError::Http(ref response)
            if response.status().as_u16() == 401 || response.status().as_u16() == 403
    ) {
        LoomError::new(
            ErrorCode::AuthenticationFailed,
            "WebSocket authentication was rejected",
            false,
        )
    } else if matches!(
        error,
        TungsteniteError::Url(
            tokio_tungstenite::tungstenite::error::UrlError::TlsFeatureNotEnabled
        )
    ) {
        LoomError::new(
            ErrorCode::Internal,
            "this WebSocket client was built without TLS support and cannot use a wss:// endpoint; \
             connect to a loopback worker over ws:// or install a build with the rustls TLS feature",
            false,
        )
    } else if let Some(detail) = tls_failure_detail(&error) {
        LoomError::new(
            ErrorCode::Internal,
            format!(
                "TLS handshake with the worker failed ({detail}); verify that the worker's \
                 certificate is valid for its hostname and trust its issuing CA with --ca or \
                 LOOM_TLS_CA"
            ),
            false,
        )
    } else if error.to_string().to_ascii_lowercase().contains("timed out") {
        LoomError::new(
            ErrorCode::DeadlineExceeded,
            "worker connection timed out",
            true,
        )
    } else if error
        .to_string()
        .to_ascii_lowercase()
        .contains("connection refused")
    {
        LoomError::new(
            ErrorCode::ProviderUnavailable,
            "connection refused by remote worker",
            true,
        )
    } else {
        LoomError::new(
            ErrorCode::Internal,
            "could not open the worker WebSocket; check the URL and network access",
            true,
        )
    }
}

pub fn tls_failure_detail(error: &TungsteniteError) -> Option<String> {
    match error {
        TungsteniteError::Tls(tls) => Some(tls.to_string()),
        TungsteniteError::Io(io_error) => {
            let message = io_error.to_string();
            let lowercase = message.to_ascii_lowercase();
            TLS_FAILURE_MARKERS
                .iter()
                .any(|marker| lowercase.contains(marker))
                .then_some(message)
        }
        _ => None,
    }
}
