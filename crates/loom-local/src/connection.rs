//! Opaque native transport handles.
//!
//! The UI holds these instead of backend types, so it depends only on the
//! native launcher (`loom-local`) and never links the backend implementation.

use std::{
    collections::HashMap,
    env,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, mpsc as std_mpsc},
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use loom_core::{ErrorCode, LoomError, RequestId, Result};
use loom_protocol::{
    ClientFrame, DEFAULT_MAX_IN_FLIGHT_CONTROL_REQUESTS, DEFAULT_MAX_IN_FLIGHT_REQUESTS,
    RequestEnvelope, ResponseEnvelope, decode_event, decode_response, encode_client_frame,
    encode_request, frame_len,
};
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    time::Instant,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message as ClientMessage};

use crate::transport::{
    MAX_FRAME_BYTES_ENV, WebSocketTransport, frame_too_large_error, resolve_max_frame_bytes,
    socket_error, text_frame_error,
};

/// Settings the launcher passes to the native remote transport.
///
/// `ca_certificate` is added to the OS trust roots rather than replacing them,
/// and `allow_insecure_remote` is the only way to reach a plaintext `ws://`
/// worker that is not on the local machine. Both are operator decisions, so
/// neither has a silent default.
///
/// The frame-size limit is not a field here: it is an argument of
/// [`RemoteConnection::connect_with_max_frame_bytes`], which
/// [`RemoteConnection::connect`] defaults from
/// [`crate::MAX_FRAME_BYTES_ENV`] and
/// [`crate::DEFAULT_MAX_FRAME_BYTES`].
#[derive(Clone, Debug, Default)]
pub struct RemoteConnectionOptions {
    /// PEM file whose certificates are trusted in addition to the OS roots.
    pub ca_certificate: Option<PathBuf>,
    /// Explicit opt-in that permits plaintext `ws://` to a non-loopback host.
    pub allow_insecure_remote: bool,
}

impl RemoteConnectionOptions {
    /// Builds the transport for one endpoint with `max_frame_bytes` applied.
    ///
    /// [`WebSocketTransport::with_max_frame_bytes`] validates the
    /// limit, so an unusable value fails before a connection is attempted.
    fn transport(
        &self,
        url: &str,
        token: &str,
        max_frame_bytes: usize,
    ) -> Result<WebSocketTransport> {
        let transport = WebSocketTransport::new(url, token)
            .with_max_frame_bytes(max_frame_bytes)?
            .with_insecure_remote_allowed(self.allow_insecure_remote);
        match self.ca_certificate.as_deref() {
            Some(certificate) => transport.with_ca_certificate_file(certificate),
            None => Ok(transport),
        }
    }
}

/// Process-wide Tokio runtime shared by all native WebSocket connections.
fn shared_runtime() -> Result<&'static tokio::runtime::Runtime> {
    static RUNTIME: OnceLock<std::result::Result<tokio::runtime::Runtime, String>> =
        OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("loom-remote-io")
                .enable_all()
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| {
            LoomError::new(
                ErrorCode::Internal,
                format!("could not create remote client runtime: {error}"),
                false,
            )
        })
}

type StreamCallback = Box<dyn Fn(ResponseEnvelope) -> bool + Send>;

enum ActorCommand {
    Request {
        request_id: RequestId,
        frame: Vec<u8>,
        reply: oneshot::Sender<ResponseEnvelope>,
    },
    CancelPending {
        request_id: RequestId,
    },
    Subscribe {
        request_id: RequestId,
        frame: Vec<u8>,
        on_response: StreamCallback,
    },
    Unsubscribe {
        request_id: RequestId,
    },
    Close {
        done: oneshot::Sender<Result<()>>,
    },
}

struct RemoteConnectionInner {
    commands: mpsc::UnboundedSender<ActorCommand>,
    closed: Arc<Mutex<Option<LoomError>>>,
    max_frame_bytes: usize,
    ordinary_gate: Arc<Semaphore>,
    control_gate: Arc<Semaphore>,
}

/// A multiplexed WebSocket connection to a remote worker.
///
/// Requests and server-push subscriptions share one split WebSocket driven by
/// a background I/O task on the shared native runtime, correlating replies by
/// [`RequestId`] so slow calls never head-of-line block control requests or
/// concurrent views.
#[derive(Clone)]
pub struct RemoteConnection {
    runtime: &'static tokio::runtime::Runtime,
    inner: Arc<RemoteConnectionInner>,
    secure_for_secrets: bool,
}

/// Keeps a server-push subscription active until dropped, when it sends
/// [`ClientFrame::Cancel`] to the worker.
pub struct RemoteSubscription {
    request_id: RequestId,
    commands: mpsc::UnboundedSender<ActorCommand>,
}

impl Drop for RemoteSubscription {
    fn drop(&mut self) {
        let _ = self.commands.send(ActorCommand::Unsubscribe {
            request_id: self.request_id,
        });
    }
}

/// Deadline applied to a remote request that does not name its own.
///
/// This default is larger than the server's own default request timeout, so a
/// healthy but slow request is still answered before the client gives up; a
/// caller with a different bound uses
/// [`RemoteConnection::request_with_timeout`].
pub const DEFAULT_REQUEST_TIMEOUT: Duration = loom_protocol::CLIENT_REQUEST_TIMEOUT;

const BACKPRESSURE_RETRY_DELAYS: [Duration; 6] = [
    Duration::from_millis(100),
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(3),
];

impl RemoteConnection {
    /// Connects to `url`, limiting every WebSocket frame to the limit this
    /// process resolves from [`crate::MAX_FRAME_BYTES_ENV`], or to the
    /// documented [`crate::DEFAULT_MAX_FRAME_BYTES`] (4 MiB) when the
    /// variable is unset.
    ///
    /// The variable is the surface a launcher and a deployment already have for
    /// the remote settings it does not carry as options; a caller that wants an
    /// explicit bound uses [`RemoteConnection::connect_with_max_frame_bytes`].
    pub fn connect(
        url: &str,
        token: &str,
        secure_for_secrets: bool,
        options: &RemoteConnectionOptions,
    ) -> Result<Self> {
        let max_frame_bytes =
            resolve_max_frame_bytes(None, env::var(MAX_FRAME_BYTES_ENV).ok().as_deref())?;
        Self::connect_with_max_frame_bytes(url, token, secure_for_secrets, options, max_frame_bytes)
    }

    /// Connects to `url` with an explicit frame-size limit.
    ///
    /// A request or response above `max_frame_bytes` fails as
    /// `payload_too_large`, naming the request, the received size, and the
    /// limit, instead of reading as a malformed payload. The limit must be
    /// greater than zero, and an over-limit frame is still rejected.
    pub fn connect_with_max_frame_bytes(
        url: &str,
        token: &str,
        secure_for_secrets: bool,
        options: &RemoteConnectionOptions,
        max_frame_bytes: usize,
    ) -> Result<Self> {
        let transport = options.transport(url, token, max_frame_bytes)?;
        let runtime = shared_runtime()?;
        let (tx, rx) = std_mpsc::sync_channel(1);
        runtime.spawn(async move {
            let result =
                match tokio::time::timeout(Duration::from_secs(15), transport.connect()).await {
                    Ok(result) => result,
                    Err(_) => Err(LoomError::new(
                        ErrorCode::DeadlineExceeded,
                        "worker connection timed out",
                        true,
                    )),
                };
            let _ = tx.send(result);
        });
        let connection = rx.recv().map_err(|_| {
            LoomError::new(
                ErrorCode::Internal,
                "remote connection task stopped before completing",
                true,
            )
        })??;
        let (socket, max_frame_bytes, quiet_before_ping, ping_deadline) = connection.into_parts();
        let (commands, rx) = mpsc::unbounded_channel();
        let closed = Arc::new(Mutex::new(None));
        runtime.spawn(run_connection_actor(
            socket,
            rx,
            Arc::clone(&closed),
            max_frame_bytes,
            quiet_before_ping,
            ping_deadline,
        ));
        Ok(Self {
            runtime,
            inner: Arc::new(RemoteConnectionInner {
                commands,
                closed,
                max_frame_bytes,
                ordinary_gate: Arc::new(Semaphore::new(DEFAULT_MAX_IN_FLIGHT_REQUESTS.max(1))),
                control_gate: Arc::new(Semaphore::new(
                    DEFAULT_MAX_IN_FLIGHT_CONTROL_REQUESTS.max(1),
                )),
            }),
            secure_for_secrets,
        })
    }

    /// Returns the error that ended this connection, if the socket has closed.
    pub fn closed_error(&self) -> Option<LoomError> {
        self.inner
            .closed
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// Submits a request asynchronously onto the shared native I/O runtime and
    /// invokes `on_complete` with its answer without blocking the caller or
    /// serializing behind unrelated requests.
    pub fn submit(
        &self,
        request: RequestEnvelope,
        timeout: Duration,
        on_complete: impl FnOnce(ResponseEnvelope) + Send + 'static,
    ) {
        let connection = self.clone();
        self.runtime.spawn(async move {
            let response = connection.request_async(request, timeout).await;
            on_complete(response);
        });
    }

    /// Sends a request and awaits its correlated response asynchronously.
    pub async fn request_async(
        &self,
        request: RequestEnvelope,
        timeout: Duration,
    ) -> ResponseEnvelope {
        let request_id = request.request_id;
        let frame = match encode_request(&request) {
            Ok(bytes) => bytes,
            Err(error) => {
                return ResponseEnvelope::failure(
                    request_id,
                    LoomError::new(
                        ErrorCode::MalformedPayload,
                        format!("could not encode remote request: {error}"),
                        false,
                    ),
                );
            }
        };
        if frame_len(&frame) > self.inner.max_frame_bytes {
            return ResponseEnvelope::failure(
                request_id,
                frame_too_large_error(
                    "remote request",
                    request_id,
                    frame_len(&frame),
                    self.inner.max_frame_bytes,
                ),
            );
        }
        if let Some(error) = self.closed_error() {
            return ResponseEnvelope::failure(request_id, error);
        }

        let deadline = Instant::now() + timeout;
        let gate = if request.request.is_control_or_interrupt() {
            &self.inner.control_gate
        } else {
            &self.inner.ordinary_gate
        };
        let mut delays = BACKPRESSURE_RETRY_DELAYS.iter();
        loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return ResponseEnvelope::failure(request_id, timeout_error(timeout));
            };
            let permit = match tokio::time::timeout(remaining, gate.acquire()).await {
                Ok(Ok(permit)) => permit,
                Ok(Err(_)) => {
                    return ResponseEnvelope::failure(
                        request_id,
                        LoomError::new(
                            ErrorCode::RequestCancelled,
                            "remote connection gate closed",
                            true,
                        ),
                    );
                }
                Err(_) => return ResponseEnvelope::failure(request_id, timeout_error(timeout)),
            };

            let (reply_tx, reply_rx) = oneshot::channel();
            if self
                .inner
                .commands
                .send(ActorCommand::Request {
                    request_id,
                    frame: frame.clone(),
                    reply: reply_tx,
                })
                .is_err()
            {
                let error = self.closed_error().unwrap_or_else(|| {
                    LoomError::new(
                        ErrorCode::RequestCancelled,
                        "remote server disconnected",
                        true,
                    )
                });
                return ResponseEnvelope::failure(request_id, error);
            }

            let remaining = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or(Duration::ZERO);
            let response = match tokio::time::timeout(remaining, reply_rx).await {
                Ok(Ok(response)) => response,
                Ok(Err(_)) => {
                    let error = self.closed_error().unwrap_or_else(|| {
                        LoomError::new(
                            ErrorCode::RequestCancelled,
                            "remote server disconnected",
                            true,
                        )
                    });
                    ResponseEnvelope::failure(request_id, error)
                }
                Err(_) => {
                    let _ = self
                        .inner
                        .commands
                        .send(ActorCommand::CancelPending { request_id });
                    ResponseEnvelope::failure(request_id, timeout_error(timeout))
                }
            };
            drop(permit);

            let refused = matches!(
                &response.result,
                Err(error) if error.code == ErrorCode::Backpressure
            );
            if refused
                && let Some(delay) = delays.next()
                && let Some(remaining) = deadline.checked_duration_since(Instant::now())
            {
                tokio::time::sleep((*delay).min(remaining)).await;
                continue;
            }
            return response;
        }
    }

    pub fn request(&self, request: RequestEnvelope) -> ResponseEnvelope {
        self.request_with_timeout(request, DEFAULT_REQUEST_TIMEOUT)
    }

    pub fn request_with_timeout(
        &self,
        request: RequestEnvelope,
        timeout: Duration,
    ) -> ResponseEnvelope {
        let request_id = request.request_id;
        let (tx, rx) = std_mpsc::sync_channel(1);
        self.submit(request, timeout, move |response| {
            let _ = tx.send(response);
        });
        rx.recv().unwrap_or_else(|_| {
            ResponseEnvelope::failure(
                request_id,
                LoomError::new(
                    ErrorCode::Internal,
                    "remote request task stopped before answering",
                    true,
                ),
            )
        })
    }

    /// Subscribes to a server-pushed events request on this connection.
    ///
    /// Pushed answers are delivered to `on_response`; returning `false` ends
    /// the subscription, and dropping the returned [`RemoteSubscription`]
    /// cancels it with the worker. Returns `None` if the connection is already
    /// closed or the request frame exceeds the configured limit.
    pub fn subscribe(
        &self,
        request: RequestEnvelope,
        on_response: impl Fn(ResponseEnvelope) -> bool + Send + 'static,
    ) -> Option<RemoteSubscription> {
        if self.closed_error().is_some() {
            return None;
        }
        let request_id = request.request_id;
        let frame = encode_client_frame(&ClientFrame::Subscribe(Box::new(request))).ok()?;
        if frame_len(&frame) > self.inner.max_frame_bytes {
            return None;
        }
        self.inner
            .commands
            .send(ActorCommand::Subscribe {
                request_id,
                frame,
                on_response: Box::new(on_response),
            })
            .ok()?;
        Some(RemoteSubscription {
            request_id,
            commands: self.inner.commands.clone(),
        })
    }

    pub fn close(&self) -> Result<()> {
        if self.closed_error().is_some() {
            return Ok(());
        }
        let (done_tx, done_rx) = oneshot::channel();
        if self
            .inner
            .commands
            .send(ActorCommand::Close { done: done_tx })
            .is_err()
        {
            return Ok(());
        }
        let (tx, rx) = std_mpsc::sync_channel(1);
        self.runtime.spawn(async move {
            let result = match tokio::time::timeout(Duration::from_secs(5), done_rx).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) | Err(_) => Ok(()),
            };
            let _ = tx.send(result);
        });
        rx.recv().unwrap_or(Ok(()))
    }

    pub fn secure_for_secrets(&self) -> bool {
        self.secure_for_secrets
    }
}

fn timeout_error(timeout: Duration) -> LoomError {
    LoomError::new(
        ErrorCode::DeadlineExceeded,
        format!(
            "worker did not answer within {}s; it may be stalled or unreachable",
            timeout.as_secs()
        ),
        true,
    )
}

async fn run_connection_actor(
    socket: WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    mut commands: mpsc::UnboundedReceiver<ActorCommand>,
    closed: Arc<Mutex<Option<LoomError>>>,
    max_frame_bytes: usize,
    quiet_before_ping: Duration,
    ping_deadline: Duration,
) {
    let (mut sink, mut stream) = socket.split();
    let mut pending: HashMap<RequestId, oneshot::Sender<ResponseEnvelope>> = HashMap::new();
    let mut streams: HashMap<RequestId, StreamCallback> = HashMap::new();
    let mut awaiting_pong = false;
    let ping_timer = tokio::time::sleep(quiet_before_ping);
    tokio::pin!(ping_timer);

    let close_reason = loop {
        tokio::select! {
            command = commands.recv() => {
                let Some(command) = command else {
                    let _ = sink.send(ClientMessage::Close(None)).await;
                    break LoomError::new(
                        ErrorCode::RequestCancelled,
                        "remote connection closed",
                        true,
                    );
                };
                match command {
                    ActorCommand::Request { request_id, frame, reply } => {
                        pending.insert(request_id, reply);
                        if let Err(error) = sink.send(ClientMessage::Binary(frame.into())).await {
                            break socket_error(error);
                        }
                    }
                    ActorCommand::CancelPending { request_id } => {
                        if pending.remove(&request_id).is_some()
                            && let Ok(frame) = encode_client_frame(&ClientFrame::Cancel { request_id })
                            && frame_len(&frame) <= max_frame_bytes
                        {
                            let _ = sink.send(ClientMessage::Binary(frame.into())).await;
                        }
                    }
                    ActorCommand::Subscribe { request_id, frame, on_response } => {
                        if let Err(error) = sink.send(ClientMessage::Binary(frame.into())).await {
                            drop(on_response);
                            break socket_error(error);
                        }
                        streams.insert(request_id, on_response);
                    }
                    ActorCommand::Unsubscribe { request_id } => {
                        if streams.remove(&request_id).is_some()
                            && let Ok(frame) = encode_client_frame(&ClientFrame::Cancel { request_id })
                            && frame_len(&frame) <= max_frame_bytes
                        {
                            let _ = sink.send(ClientMessage::Binary(frame.into())).await;
                        }
                    }
                    ActorCommand::Close { done } => {
                        let result = sink.send(ClientMessage::Close(None)).await.map_err(socket_error);
                        let _ = done.send(result);
                        break LoomError::new(
                            ErrorCode::RequestCancelled,
                            "remote connection was closed by the client",
                            true,
                        );
                    }
                }
            }
            inbound = stream.next() => {
                awaiting_pong = false;
                ping_timer.as_mut().reset(Instant::now() + quiet_before_ping);
                let Some(message) = inbound else {
                    break LoomError::new(
                        ErrorCode::RequestCancelled,
                        "remote server disconnected",
                        true,
                    );
                };
                match message {
                    Err(error) => break socket_error(error),
                    Ok(ClientMessage::Text(_)) => break text_frame_error(),
                    Ok(ClientMessage::Ping(payload)) => {
                        if let Err(error) = sink.send(ClientMessage::Pong(payload)).await {
                            break socket_error(error);
                        }
                    }
                    Ok(ClientMessage::Pong(_)) | Ok(ClientMessage::Frame(_)) => {}
                    Ok(ClientMessage::Close(_)) => {
                        break LoomError::new(
                            ErrorCode::RequestCancelled,
                            "remote server closed the connection",
                            true,
                        );
                    }
                    Ok(ClientMessage::Binary(bytes)) => {
                        if frame_len(&bytes) > max_frame_bytes {
                            if let Ok(response) = decode_response(&bytes) {
                                let request_id = response.request_id;
                                let error = frame_too_large_error(
                                    "remote response",
                                    request_id,
                                    bytes.len(),
                                    max_frame_bytes,
                                );
                                if let Some(reply) = pending.remove(&request_id) {
                                    let _ = reply.send(ResponseEnvelope::failure(request_id, error));
                                } else if let Some(callback) = streams.remove(&request_id) {
                                    let _ = callback(ResponseEnvelope::failure(request_id, error));
                                }
                            } else {
                                log::warn!(
                                    "dropped an oversized remote frame of {} bytes above the \
                                     configured frame size limit of {} bytes",
                                    bytes.len(),
                                    max_frame_bytes
                                );
                            }
                            continue;
                        }
                        if let Ok(response) = decode_response(&bytes) {
                            let request_id = response.request_id;
                            if let Some(callback) = streams.get(&request_id) {
                                if !callback(response) {
                                    streams.remove(&request_id);
                                    if let Ok(frame) =
                                        encode_client_frame(&ClientFrame::Cancel { request_id })
                                        && frame_len(&frame) <= max_frame_bytes
                                    {
                                        let _ = sink.send(ClientMessage::Binary(frame.into())).await;
                                    }
                                }
                            } else if let Some(reply) = pending.remove(&request_id) {
                                let _ = reply.send(response);
                            }
                            continue;
                        }
                        if decode_event(&bytes).is_ok() {
                            continue;
                        }
                        break LoomError::malformed_payload(
                            "remote binary frame is not a Loom response or event",
                        );
                    }
                }
            }
            () = &mut ping_timer => {
                if awaiting_pong {
                    break LoomError::new(
                        ErrorCode::RequestCancelled,
                        "the connection to the worker stopped responding",
                        true,
                    );
                }
                if let Err(error) = sink.send(ClientMessage::Ping(Vec::new().into())).await {
                    break socket_error(error);
                }
                awaiting_pong = true;
                ping_timer.as_mut().reset(Instant::now() + ping_deadline);
            }
        }
    };

    if let Ok(mut guard) = closed.lock() {
        guard.get_or_insert_with(|| close_reason.clone());
    }
    for (request_id, reply) in pending.drain() {
        let _ = reply.send(ResponseEnvelope::failure(request_id, close_reason.clone()));
    }
    streams.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::http::header::SEC_WEBSOCKET_PROTOCOL;

    #[tokio::test]
    async fn idle_connection_actor_detects_silent_peer_via_keepalive_ping() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let silent_peer = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _socket = tokio_tungstenite::accept_hdr_async(
                stream,
                |_: &tokio_tungstenite::tungstenite::handshake::server::Request,
                 mut response: tokio_tungstenite::tungstenite::handshake::server::Response| {
                    response.headers_mut().insert(
                        SEC_WEBSOCKET_PROTOCOL,
                        loom_protocol::WIRE_SUBPROTOCOL.parse().unwrap(),
                    );
                    Ok(response)
                },
            )
            .await
            .unwrap();
            // Never read frames, simulating a silently dropped NAT/Tailscale socket.
            std::future::pending::<()>().await;
        });

        let mut ws = WebSocketTransport::new(url, "token")
            .connect()
            .await
            .unwrap();
        ws.set_keepalive_timings(Duration::from_millis(40), Duration::from_millis(80));
        let (socket, max_frame_bytes, quiet_before_ping, ping_deadline) = ws.into_parts();
        let (_commands, rx) = mpsc::unbounded_channel();
        let closed = Arc::new(Mutex::new(None));
        let actor = tokio::spawn(run_connection_actor(
            socket,
            rx,
            Arc::clone(&closed),
            max_frame_bytes,
            quiet_before_ping,
            ping_deadline,
        ));

        tokio::time::timeout(Duration::from_secs(2), actor)
            .await
            .expect("idle actor should detect the silent peer")
            .unwrap();
        let error = closed
            .lock()
            .unwrap()
            .clone()
            .expect("closed error should be recorded");
        assert_eq!(error.code, ErrorCode::RequestCancelled);
        assert!(error.message.contains("stopped responding"), "{error:?}");
        silent_peer.abort();
    }
}
