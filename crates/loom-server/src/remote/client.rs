//! Native WebSocket client re-exports from `loom_protocol::ws_client`.

pub use loom_protocol::ws_client::{WebSocketConnection, WebSocketTransport};
#[cfg(test)]
pub(super) use loom_protocol::ws_client::{
    client_tls_config, insecure_remote_host, websocket_connect_error,
};
