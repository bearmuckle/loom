//! Streamable HTTP transport: a `POST /mcp` JSON-RPC endpoint, the
//! server-to-client SSE stream of `GET /mcp`, bearer-auth middleware, and a TLS
//! listener that mirrors the worker's `--tls-cert` / `--tls-key` shape.
//!
//! `POST /mcp` answers one JSON-RPC message or batch with `application/json`, so
//! a caller that only polls `status` and the event resources needs nothing else.
//! `initialize` assigns an `Mcp-Session-Id`, and `GET /mcp` with that header and
//! `Accept: text/event-stream` is the server-to-client stream that carries the
//! notifications of every session that MCP session follows. `DELETE /mcp` drops
//! the session, its stream, and its watchers.

use std::{
    convert::Infallible,
    future::Future,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio_rustls::{TlsAcceptor, server::TlsStream};

use crate::config::{
    AppState, Config, allowed_hosts, normalize_host, server_tls_config, validate_bind,
};
use crate::jsonrpc::{self, ClientContext};
use crate::notify::Hub;

/// How long one TLS handshake may take in a per-connection task.
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// The header that names one MCP session on this transport.
pub const SESSION_HEADER: &str = "mcp-session-id";

/// The longest accepted `Mcp-Session-Id` value.
const MAX_SESSION_ID_LEN: usize = 128;

/// How long an idle server-to-client stream waits before it writes a keep-alive
/// comment, so a proxy between the client and this server does not close it.
const STREAM_KEEP_ALIVE: Duration = Duration::from_secs(15);

/// The router an HTTP listener serves. Only `/mcp` requires the bearer token;
/// `/health` stays open for operators and overlays.
pub fn app(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/mcp",
            post(handle_mcp).get(handle_stream).delete(handle_delete),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_bearer,
        ))
        .route("/health", get(handle_health))
        .with_state(state)
}

async fn handle_health() -> &'static str {
    "ok\n"
}

async fn require_bearer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    if let Some(response) = reject_bad_host_or_origin(&state, &headers) {
        return response;
    }
    if !authenticate(&state, &headers) {
        let mut response = json_response(
            StatusCode::UNAUTHORIZED,
            &json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {
                    "code": -32001,
                    "message": "unauthorized: present the operator bearer token",
                },
            }),
        );
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
        return response;
    }
    next.run(request).await
}

/// Rejects a `Host`/`Origin` that is not in the bind-derived allowlist, which
/// is what stops a browser page from rebinding the operator's loopback
/// listener to an attacker-controlled hostname.
fn reject_bad_host_or_origin(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    let hosts = allowed_hosts(&state.config);
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(|value| normalize_host(host_from_header(value)))
        .unwrap_or_default();
    if !hosts.contains(&host) {
        return Some(bad_host_or_origin());
    }
    if let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    {
        let scheme = origin
            .split_once("://")
            .map(|(scheme, _)| scheme)
            .unwrap_or("");
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return Some(bad_host_or_origin());
        }
        let Some(origin_host) = origin_host(origin) else {
            return Some(bad_host_or_origin());
        };
        let origin_host = normalize_host(origin_host);
        if !hosts.contains(&origin_host) {
            return Some(bad_host_or_origin());
        }
    }
    None
}

fn bad_host_or_origin() -> Response {
    json_response(
        StatusCode::BAD_REQUEST,
        &json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": { "code": -32600, "message": "untrusted Host or Origin header" },
        }),
    )
}

/// Extracts the host portion of a `Host` header, keeping IPv6 brackets for
/// normalization to strip.
fn host_from_header(value: &str) -> &str {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix('[')
        && let Some(close) = rest.find(']')
    {
        return &value[..=1 + close];
    }
    value.rsplit_once(':').map_or(value, |(host, _)| host)
}

/// Extracts the host portion of an `Origin` header.
fn origin_host(origin: &str) -> Option<&str> {
    let rest = origin.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    Some(host_from_header(authority))
}

/// A stream that completes the TLS handshake on the first read or write, in
/// the per-connection task `axum::serve` spawns, instead of holding the accept
/// loop while a client stalls.
struct LazyTlsStream {
    state: TlsState,
}

enum TlsState {
    Handshaking(Pin<Box<dyn Future<Output = io::Result<TlsStream<tokio::net::TcpStream>>> + Send>>),
    Established(Box<TlsStream<tokio::net::TcpStream>>),
    Failed(String),
}

impl LazyTlsStream {
    fn new(stream: tokio::net::TcpStream, acceptor: TlsAcceptor) -> Self {
        let handshake = async move {
            match tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                Ok(Ok(stream)) => Ok(stream),
                Ok(Err(error)) => Err(error),
                Err(_) => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "TLS handshake timed out",
                )),
            }
        };
        Self {
            state: TlsState::Handshaking(Box::pin(handshake)),
        }
    }

    fn poll_ready(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<&mut TlsStream<tokio::net::TcpStream>>> {
        let this = self.get_mut();
        loop {
            if let TlsState::Established(ref mut stream) = this.state {
                return Poll::Ready(Ok(stream.as_mut()));
            }
            if let TlsState::Failed(ref message) = this.state {
                return Poll::Ready(Err(io::Error::other(message.clone())));
            }
            let state = std::mem::replace(&mut this.state, TlsState::Failed(String::new()));
            let TlsState::Handshaking(mut handshake) = state else {
                unreachable!("poll_ready reached a non-handshaking state");
            };
            match handshake.as_mut().poll(cx) {
                Poll::Ready(Ok(stream)) => {
                    this.state = TlsState::Established(Box::new(stream));
                }
                Poll::Ready(Err(error)) => {
                    let message = error.to_string();
                    this.state = TlsState::Failed(message.clone());
                    return Poll::Ready(Err(io::Error::other(message)));
                }
                Poll::Pending => {
                    this.state = TlsState::Handshaking(handshake);
                    return Poll::Pending;
                }
            }
        }
    }
}

impl AsyncRead for LazyTlsStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.poll_ready(cx) {
            Poll::Ready(Ok(stream)) => unsafe { Pin::new_unchecked(stream) }.poll_read(cx, buf),
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl AsyncWrite for LazyTlsStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.poll_ready(cx) {
            Poll::Ready(Ok(stream)) => unsafe { Pin::new_unchecked(stream) }.poll_write(cx, buf),
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match &mut this.state {
            TlsState::Established(stream) => {
                unsafe { Pin::new_unchecked(stream.as_mut()) }.poll_flush(cx)
            }
            _ => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match &mut this.state {
            TlsState::Established(stream) => {
                unsafe { Pin::new_unchecked(stream.as_mut()) }.poll_shutdown(cx)
            }
            _ => Poll::Ready(Ok(())),
        }
    }
}

/// A listening socket that accepts the raw TCP stream and defers the TLS
/// handshake to the per-connection task, so `axum::serve` handles HTTPS with
/// the same router as the plaintext listener.
struct TlsListener {
    listener: TcpListener,
    acceptor: TlsAcceptor,
}

impl TlsListener {
    fn new(listener: TcpListener, acceptor: TlsAcceptor) -> Self {
        Self { listener, acceptor }
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = LazyTlsStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.listener.accept().await {
                Ok((stream, address)) => {
                    return (LazyTlsStream::new(stream, self.acceptor.clone()), address);
                }
                Err(error) => {
                    log::warn!("MCP TLS listener could not accept a connection: {error}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}

/// A running HTTP listener.
pub struct RunningServer {
    pub local_addr: SocketAddr,
    pub task: tokio::task::JoinHandle<()>,
    /// The MCP sessions this server follows sessions for, exposed so a test can
    /// drive the server-to-client stream.
    pub hub: Arc<Hub>,
    shutdown: watch::Sender<bool>,
}

impl RunningServer {
    /// Stops accepting new connections and lets in-flight requests finish.
    pub fn shutdown(&self) {
        let _ = self.shutdown.send(true);
    }
}

/// Validates the bind policy, builds and validates TLS before binding, binds,
/// and serves the router. The task runs until aborted or the listener fails.
pub async fn serve(config: Config) -> Result<RunningServer, String> {
    validate_bind(&config)?;
    let acceptor = match &config.tls {
        Some(tls) => Some(TlsAcceptor::from(server_tls_config(tls).map_err(
            |error| format!("could not build the MCP TLS listener: {error}"),
        )?)),
        None => None,
    };
    let listener = TcpListener::bind(config.bind).await.map_err(|error| {
        format!(
            "could not bind the MCP listener to {}: {error}",
            config.bind
        )
    })?;
    let local_addr = listener.local_addr().map_err(|error| error.to_string())?;
    let state = Arc::new(AppState::new(config.clone()));
    let hub = Arc::clone(&state.hub);
    let router = app(state);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let task = tokio::spawn(async move {
        let shutdown = async move {
            let mut rx = shutdown_rx;
            while !*rx.borrow() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
        };
        let result = match acceptor {
            Some(acceptor) => {
                let listener = TlsListener::new(listener, acceptor);
                axum::serve(listener, router)
                    .with_graceful_shutdown(shutdown)
                    .await
            }
            None => {
                axum::serve(listener, router)
                    .with_graceful_shutdown(shutdown)
                    .await
            }
        };
        if let Err(error) = result {
            log::error!("MCP HTTP listener failed: {error}");
        }
    });
    Ok(RunningServer {
        local_addr,
        task,
        hub,
        shutdown: shutdown_tx,
    })
}

/// Whether the caller's `Authorization: Bearer <token>` matches the operator
/// token.
fn authenticate(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let Some(token) = value.strip_prefix("Bearer ") else {
        return false;
    };
    state.config.authenticates(token)
}

async fn handle_mcp(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    if !content_type_is_json(&headers) {
        return json_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            &json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": "Content-Type must be application/json" },
            }),
        );
    }
    let session = match session_id(&headers) {
        Ok(session) => session,
        Err(_) => return bad_session_id(),
    };
    let value: Value = match serde_json::from_str(&body) {
        Ok(value) => value,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": "parse error" },
                }),
            );
        }
    };
    let is_batch = value.is_array();
    let messages: Vec<Value> = if is_batch {
        value.as_array().cloned().unwrap_or_default()
    } else {
        vec![value]
    };
    if messages.is_empty() {
        return json_response(
            StatusCode::OK,
            &json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32600, "message": "an empty batch is not a request" },
            }),
        );
    }
    if messages.len() > state.limits.max_batch_requests {
        return json_response(
            StatusCode::OK,
            &json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32600, "message": "batch is too large" },
            }),
        );
    }
    let permit = match state.limits.concurrent.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return json_response(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32000, "message": "too many concurrent requests" },
                }),
            );
        }
    };
    let request_timeout = state.limits.request_timeout;
    let client = ClientContext {
        session_id: session.clone(),
    };
    let initializing = messages.iter().any(is_initialize);
    let process = async move {
        let _permit = permit;
        process_messages(&state, &client, &messages, is_batch).await
    };
    let mut response = match tokio::time::timeout(request_timeout, process).await {
        Ok(response) => response,
        Err(_) => json_response(
            StatusCode::GATEWAY_TIMEOUT,
            &json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32000, "message": "request timed out" },
            }),
        ),
    };
    // `initialize` is where this transport assigns the session id the client
    // keeps: it names the server-to-client stream the client opens next, and no
    // other request invents one.
    if session.is_none()
        && initializing
        && let Ok(value) = HeaderValue::from_str(&loom_core::RequestId::new().to_string())
    {
        response.headers_mut().insert(SESSION_HEADER, value);
    }
    response
}

/// `GET /mcp`: the server-to-client stream. Notifications for every session this
/// MCP session follows are written here as SSE `message` events; keep-alive
/// comments hold the stream open while nothing happens.
async fn handle_stream(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !accepts_event_stream(&headers) {
        return json_response(
            StatusCode::NOT_ACCEPTABLE,
            &json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {
                    "code": -32600,
                    "message": "GET /mcp is the server-to-client stream: send \
                                Accept: text/event-stream and an Mcp-Session-Id",
                },
            }),
        );
    }
    let session = match session_id(&headers) {
        Ok(Some(session)) => session,
        Ok(None) => return session_required(),
        Err(_) => return bad_session_id(),
    };
    let (tx, rx) = mpsc::unbounded_channel::<Value>();
    // The sink handle travels inside the stream, so a client that disconnects
    // drops the body, detaches the stream, and stops receiving notifications.
    let sink = state.hub.connect(&session, tx);
    let stream = futures_util::stream::unfold((sink, rx), |(sink, mut rx)| async move {
        match tokio::time::timeout(STREAM_KEEP_ALIVE, rx.recv()).await {
            Ok(Some(notification)) => {
                let payload = format!("event: message\ndata: {notification}\n\n");
                Some((Ok::<Bytes, Infallible>(Bytes::from(payload)), (sink, rx)))
            }
            Ok(None) => None,
            Err(_) => Some((
                Ok::<Bytes, Infallible>(Bytes::from_static(b": keep-alive\n\n")),
                (sink, rx),
            )),
        }
    });
    let mut response = Response::new(Body::from_stream(stream));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

/// `DELETE /mcp`: ends one MCP session, so its stream detaches and every watcher
/// it started stops instead of polling a worker nobody reads.
async fn handle_delete(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    match session_id(&headers) {
        Ok(Some(session)) => {
            state.hub.drop_client(&session);
            log::debug!("MCP session '{session}' ended");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(None) => session_required(),
        Err(_) => bad_session_id(),
    }
}

fn is_initialize(message: &Value) -> bool {
    message.get("method").and_then(Value::as_str) == Some("initialize")
}

/// The `Mcp-Session-Id` the caller presented, when it presented one. `Err` means
/// the header is present but is not a session id.
fn session_id(headers: &HeaderMap) -> Result<Option<String>, &'static str> {
    let Some(value) = headers.get(SESSION_HEADER) else {
        return Ok(None);
    };
    let Ok(value) = value.to_str() else {
        return Err("invalid Mcp-Session-Id header");
    };
    let value = value.trim();
    if value.is_empty()
        || value.len() > MAX_SESSION_ID_LEN
        || !value.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
    {
        return Err("invalid Mcp-Session-Id header");
    }
    Ok(Some(value.to_owned()))
}

fn bad_session_id() -> Response {
    json_response(
        StatusCode::BAD_REQUEST,
        &json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": { "code": -32600, "message": "invalid Mcp-Session-Id header" },
        }),
    )
}

fn session_required() -> Response {
    json_response(
        StatusCode::BAD_REQUEST,
        &json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": {
                "code": -32600,
                "message": "this request needs the Mcp-Session-Id that initialize assigned",
            },
        }),
    )
}

/// Whether the caller accepted `text/event-stream`, as the specification requires
/// of a client that opens the server-to-client stream.
fn accepts_event_stream(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|media| media.split(';').next().unwrap_or_default().trim())
        .any(|media| {
            media.eq_ignore_ascii_case("text/event-stream")
                || media.eq_ignore_ascii_case("text/*")
                || media == "*/*"
        })
}

async fn process_messages(
    state: &AppState,
    client: &ClientContext,
    messages: &[Value],
    is_batch: bool,
) -> Response {
    let mut responses = Vec::new();
    for message in messages {
        if let Some(response) = jsonrpc::handle_message_with(state, client, message).await {
            responses.push(response);
        }
    }
    if responses.is_empty() {
        StatusCode::ACCEPTED.into_response()
    } else if is_batch {
        json_response(StatusCode::OK, &Value::Array(responses))
    } else {
        json_response(StatusCode::OK, &responses[0])
    }
}

fn content_type_is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
}

fn json_response(status: StatusCode, value: &Value) -> Response {
    let mut response = (status, value.to_string()).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}
