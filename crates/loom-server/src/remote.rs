use std::{
    collections::HashMap,
    fmt, fs, io,
    net::{IpAddr, SocketAddr},
    path::Path,
    sync::Arc,
    time::Duration,
};

use axum::{
    Router,
    extract::{
        State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    http::{
        HeaderMap, StatusCode,
        header::{AUTHORIZATION, SEC_WEBSOCKET_PROTOCOL},
    },
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{SinkExt, StreamExt};
use loom_core::{ErrorCode, LoomError, RequestId, Result};
use loom_protocol::{
    ClientFrame, ClientRequest, RequestEnvelope, ResponseEnvelope, SOURCE_TRANSFER_TIMEOUT,
    decode_client_frame, decode_request, encode_response,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
    task::{JoinHandle, spawn_blocking},
    time::{Instant, interval, timeout},
};
use tokio_rustls::TlsAcceptor;

use super::{AuthTokenStore, GitHubSignInConfig, InProcessBackend, InProcessConnection};

const DEFAULT_WS_PATH: &str = "/ws";
const DEFAULT_HEARTBEAT: Duration = Duration::from_secs(15);
/// Missed heartbeat ticks tolerated before closing an inactive socket.
///
/// With the 15 s heartbeat this gives a 90 s inactivity window: pings still
/// fire every 15 s to keep NATs and Tailscale proxies warm, while brief path
/// switches or mobile browser background throttling do not tear down a healthy
/// socket.
const HEARTBEAT_TIMEOUT_MULTIPLIER: u32 = 6;
/// Deadline applied to a request that transfers no source.
///
/// A request that clones a repository or copies a folder lasts as long as the
/// transfer does, so it is bounded by [`SOURCE_TRANSFER_TIMEOUT`] instead; see
/// [`server::request_deadline`].
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
use loom_protocol::ws_client::frame_too_large_error;
pub use loom_protocol::ws_client::{
    DEFAULT_MAX_FRAME_BYTES, MAX_FRAME_BYTES_ENV, MAX_FRAME_BYTES_FLAG, WEBSOCKET_TLS_SUPPORTED,
    parse_max_frame_bytes, resolve_max_frame_bytes,
};
#[cfg(test)]
use loom_protocol::ws_client::{OversizedFrameAction, oversized_inbound_frame_action};
/// WebSocket close code 1009, "message too big".
///
/// An oversized frame that names no request is closed with this code and a
/// reason carrying the same size-and-limit explanation, because there is no
/// request id to answer under.
const CLOSE_MESSAGE_TOO_BIG: u16 = 1009;
/// Close code sent when a person's session access is revoked.
const CLOSE_POLICY_VIOLATION: u16 = 1008;
const DEFAULT_OUTGOING_CAPACITY: usize = 128;
/// Most ordinary requests one connection may have in flight at once, and most
/// control and interrupt requests, counted separately.
pub use loom_protocol::{DEFAULT_MAX_IN_FLIGHT_CONTROL_REQUESTS, DEFAULT_MAX_IN_FLIGHT_REQUESTS};
/// How long an incoming TLS handshake may take before the listener drops it.
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Most connections one listener accepts without a credential at once.
pub const DEFAULT_MAX_ANONYMOUS_CONNECTIONS: usize = 32;
/// How long a connection accepted without a credential may wait to sign in.
pub const DEFAULT_SIGN_IN_TIMEOUT: Duration = Duration::from_secs(600);

/// The close reason for an oversized frame that names no request.
///
/// A WebSocket close reason is limited to 123 bytes, so this carries the two
/// numbers and nothing else.
fn frame_too_large_close_reason(received: usize, limit: usize) -> String {
    format!("frame of {received} bytes over the configured {limit}-byte limit")
}

mod client;
mod server;
mod subscription;
#[cfg(test)]
mod tests;
mod tls;

pub use client::{WebSocketConnection, WebSocketTransport};
pub use server::{RemoteServer, RemoteServerConfig, RunningRemoteServer};
pub use tls::ServerTlsConfig;

#[cfg(test)]
use client::*;
#[cfg(test)]
use server::*;
use tls::*;
