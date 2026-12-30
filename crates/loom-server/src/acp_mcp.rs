//! Loopback Streamable-HTTP MCP bridge for ACP-driven sessions.
//!
//! External ACP harnesses (such as `agy acp`) run their own model loop and tool
//! execution with `capabilities.tool_calling = false`, so they do not invoke
//! Loom's native tool-calling loop. To let an ACP session delegate, inspect,
//! message, review, and integrate Loom sub-agents, this module hosts one lazy
//! loopback (`127.0.0.1:0`) HTTP JSON-RPC MCP server per [`InProcessBackend`],
//! with one route `/mcp/{session_id}` per session protected by a random 256-bit
//! Bearer token and backed directly by that session's [`ToolExtension`]
//! (`ProjectAgentTools`).

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::post,
};
use loom_core::{AgentSessionId, ErrorCode, LoomError, McpHttpServerConfig, Result, ToolCallId};
use loom_model::ToolCall;
use loom_tools::ToolExtension;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

/// Logical MCP server name prefix reported to ACP `session/new` and
/// `session/load` (`mcpServers[].name`).
pub(crate) const LOOM_PROJECT_MCP_NAME: &str = "loom-project";

/// Per-session MCP server name (`loom-project-<8hex>`).
///
/// External ACP harnesses such as `agy acp` cache Lazy MCP tool schemas under
/// `<appDataDir>/mcp/<serverName>/`. Scoping the server name per session
/// prevents concurrent sessions — or a manager and its delegated children,
/// which carry different tool sets — from clobbering each other's schema files.
pub(crate) fn session_mcp_server_name(session_id: AgentSessionId) -> String {
    let raw = session_id.to_string();
    let short = raw.split('-').next().unwrap_or(&raw);
    format!("{LOOM_PROJECT_MCP_NAME}-{short}")
}

/// Maximum accepted JSON-RPC request body size (256 KiB).
const MAX_MCP_BODY_BYTES: usize = 256 * 1024;

/// Polling cadence when an ACP session invokes `wait_for_project_children`
/// while children are still running or queued.
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Upper bound on one blocking `wait_for_project_children` MCP tool call.
const MAX_WAIT_DURATION: Duration = Duration::from_secs(10 * 60);

struct SessionMcpRoute {
    bearer_token: String,
    extension: Arc<dyn ToolExtension>,
    /// Incremented whenever an active run for this session is interrupted or
    /// paused so any blocking `wait_for_project_children` call exits promptly.
    wait_generation: Arc<AtomicU64>,
}

#[derive(Clone)]
struct BridgeState {
    routes: Arc<RwLock<HashMap<AgentSessionId, SessionMcpRoute>>>,
    stop: Arc<AtomicBool>,
    wait_signal: Arc<(Mutex<u64>, Condvar)>,
}

struct RunningBridge {
    addr: SocketAddr,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Per-backend loopback HTTP MCP server exposing session-scoped Loom project
/// tools to ACP harnesses.
pub(crate) struct AcpMcpBridge {
    routes: Arc<RwLock<HashMap<AgentSessionId, SessionMcpRoute>>>,
    stop: Arc<AtomicBool>,
    wait_signal: Arc<(Mutex<u64>, Condvar)>,
    server: Mutex<Option<RunningBridge>>,
}

impl Default for AcpMcpBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl AcpMcpBridge {
    pub(crate) fn new() -> Self {
        Self {
            routes: Arc::new(RwLock::new(HashMap::new())),
            stop: Arc::new(AtomicBool::new(false)),
            wait_signal: Arc::new((Mutex::new(0), Condvar::new())),
            server: Mutex::new(None),
        }
    }

    /// Wakes any blocking `wait_for_project_children` MCP handlers immediately
    /// when child task state changes or a wait is cancelled.
    pub(crate) fn notify_waiters(&self) {
        notify_wait_signal(&self.wait_signal);
    }

    /// Registers (or updates) the project-tool extension for `session_id` and
    /// returns the loopback HTTP MCP server descriptor to bind onto the session's
    /// ACP provider.
    ///
    /// Re-registering an existing session keeps the same URL and Bearer token so
    /// a kept ACP process remains connected seamlessly across turns and resumes.
    pub(crate) fn register_session(
        &self,
        session_id: AgentSessionId,
        extension: Arc<dyn ToolExtension>,
    ) -> Result<McpHttpServerConfig> {
        let addr = self.ensure_started()?;
        let bearer_token = {
            let mut routes = self.routes.write().map_err(|_| {
                LoomError::new(
                    ErrorCode::Internal,
                    "ACP MCP route table lock was poisoned",
                    true,
                )
            })?;
            if let Some(existing) = routes.get_mut(&session_id) {
                existing.extension = extension;
                existing.bearer_token.clone()
            } else {
                let token = generate_bearer_token()?;
                routes.insert(
                    session_id,
                    SessionMcpRoute {
                        bearer_token: token.clone(),
                        extension,
                        wait_generation: Arc::new(AtomicU64::new(0)),
                    },
                );
                token
            }
        };
        Ok(McpHttpServerConfig {
            name: session_mcp_server_name(session_id),
            url: format!("http://{addr}/mcp/{session_id}"),
            bearer_token,
        })
    }

    /// Returns the currently registered MCP server descriptor for `session_id`,
    /// if any.
    #[cfg(test)]
    pub(crate) fn server_config_for_session(
        &self,
        session_id: AgentSessionId,
    ) -> Option<McpHttpServerConfig> {
        let addr = self.server.lock().ok()?.as_ref()?.addr;
        let routes = self.routes.read().ok()?;
        let route = routes.get(&session_id)?;
        Some(McpHttpServerConfig {
            name: session_mcp_server_name(session_id),
            url: format!("http://{addr}/mcp/{session_id}"),
            bearer_token: route.bearer_token.clone(),
        })
    }

    /// Cancels any in-flight `wait_for_project_children` MCP wait for
    /// `session_id` (for example when a run is interrupted or paused).
    pub(crate) fn cancel_session_waits(&self, session_id: AgentSessionId) {
        if let Ok(routes) = self.routes.read()
            && let Some(route) = routes.get(&session_id)
        {
            route.wait_generation.fetch_add(1, Ordering::SeqCst);
        }
        self.notify_waiters();
    }

    /// Removes `session_id`'s route (for example when the session is archived or
    /// deleted).
    pub(crate) fn unregister_session(&self, session_id: AgentSessionId) {
        if let Ok(mut routes) = self.routes.write()
            && let Some(route) = routes.remove(&session_id)
        {
            route.wait_generation.fetch_add(1, Ordering::SeqCst);
        }
        self.notify_waiters();
    }

    /// Gracefully stops the loopback HTTP listener if it was started.
    pub(crate) fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(mut routes) = self.routes.write() {
            routes.clear();
        }
        self.notify_waiters();
        let running = match self.server.lock() {
            Ok(mut guard) => guard.take(),
            Err(_) => return,
        };
        if let Some(mut running) = running {
            if let Some(tx) = running.shutdown_tx.take() {
                let _ = tx.send(());
            }
            if let Some(thread) = running.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn ensure_started(&self) -> Result<SocketAddr> {
        let mut guard = self.server.lock().map_err(|_| {
            LoomError::new(
                ErrorCode::Internal,
                "ACP MCP server lock was poisoned",
                true,
            )
        })?;
        if let Some(running) = guard.as_ref() {
            return Ok(running.addr);
        }
        self.stop.store(false, Ordering::SeqCst);
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|error| {
            LoomError::new(
                ErrorCode::Internal,
                format!("could not bind loopback ACP MCP server: {error}"),
                true,
            )
        })?;
        std_listener.set_nonblocking(true).map_err(|error| {
            LoomError::new(
                ErrorCode::Internal,
                format!("could not configure loopback ACP MCP listener: {error}"),
                true,
            )
        })?;
        let addr = std_listener.local_addr().map_err(|error| {
            LoomError::new(
                ErrorCode::Internal,
                format!("could not read loopback ACP MCP address: {error}"),
                true,
            )
        })?;
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let state = BridgeState {
            routes: Arc::clone(&self.routes),
            stop: Arc::clone(&self.stop),
            wait_signal: Arc::clone(&self.wait_signal),
        };
        let thread = std::thread::Builder::new()
            .name("loom-acp-mcp".to_owned())
            .spawn(move || run_bridge_server(std_listener, state, shutdown_rx))
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::Internal,
                    format!("could not spawn ACP MCP server thread: {error}"),
                    true,
                )
            })?;
        log::debug!("[loom-server] started loopback ACP MCP bridge on {addr}");
        *guard = Some(RunningBridge {
            addr,
            shutdown_tx: Some(shutdown_tx),
            thread: Some(thread),
        });
        Ok(addr)
    }
}

impl Drop for AcpMcpBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn generate_bearer_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| {
        LoomError::new(
            ErrorCode::Internal,
            "could not generate ACP MCP bearer token",
            true,
        )
    })?;
    let mut out = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    Ok(out)
}

fn run_bridge_server(
    std_listener: std::net::TcpListener,
    state: BridgeState,
    shutdown_rx: tokio::sync::oneshot::Receiver<()>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(error) => {
            log::error!("[loom-server] could not start ACP MCP runtime: {error}");
            return;
        }
    };
    runtime.block_on(async move {
        let listener = match tokio::net::TcpListener::from_std(std_listener) {
            Ok(listener) => listener,
            Err(error) => {
                log::error!("[loom-server] could not adopt ACP MCP listener: {error}");
                return;
            }
        };
        let app = Router::new()
            .route(
                "/mcp/{session_id}",
                post(handle_mcp_post)
                    .get(|| async { StatusCode::METHOD_NOT_ALLOWED })
                    .delete(|| async { StatusCode::NO_CONTENT }),
            )
            .layer(DefaultBodyLimit::max(MAX_MCP_BODY_BYTES))
            .with_state(state);
        let serve = axum::serve(listener, app).with_graceful_shutdown(async move {
            let _ = shutdown_rx.await;
        });
        if let Err(error) = serve.await {
            log::warn!("[loom-server] ACP MCP bridge exited with error: {error}");
        }
    });
}

async fn handle_mcp_post(
    State(state): State<BridgeState>,
    Path(session_id_raw): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let Ok(uuid) = uuid::Uuid::parse_str(session_id_raw.trim()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let session_id = AgentSessionId::from_uuid(uuid);
    let Some((expected_token, extension, wait_generation)) =
        state.routes.read().ok().and_then(|routes| {
            routes.get(&session_id).map(|route| {
                (
                    route.bearer_token.clone(),
                    Arc::clone(&route.extension),
                    Arc::clone(&route.wait_generation),
                )
            })
        })
    else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.strip_prefix("Bearer "));
    let authorized = supplied.is_some_and(|token| {
        token.len() == expected_token.len()
            && bool::from(token.as_bytes().ct_eq(expected_token.as_bytes()))
    });
    if !authorized {
        return StatusCode::UNAUTHORIZED.into_response();
    }

    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                jsonrpc_error(Value::Null, -32700, format!("parse error: {error}")),
            )
            .into_response();
        }
    };

    let id = payload.get("id").cloned();
    let Some(method) = payload.get("method").and_then(Value::as_str) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            jsonrpc_error(
                id.unwrap_or(Value::Null),
                -32600,
                "invalid JSON-RPC request: missing method",
            ),
        )
        .into_response();
    };
    // JSON-RPC notifications (no id) require no response body.
    let Some(request_id) = id.filter(|v| !v.is_null()) else {
        return StatusCode::ACCEPTED.into_response();
    };
    let params = payload.get("params").cloned().unwrap_or_else(|| json!({}));

    let response = match method {
        "server/discover" | "ping" => jsonrpc_ok(request_id, json!({})),
        "initialize" => {
            let protocol_version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .unwrap_or("2025-03-26");
            jsonrpc_ok(
                request_id,
                json!({
                    "protocolVersion": protocol_version,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": session_mcp_server_name(session_id),
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            )
        }
        "tools/list" => {
            let tools: Vec<Value> = extension
                .definitions()
                .into_iter()
                .map(|def| {
                    json!({
                        "name": def.name,
                        "description": def.description,
                        "inputSchema": def.input_schema,
                    })
                })
                .collect();
            jsonrpc_ok(request_id, json!({ "tools": tools }))
        }
        "tools/call" => {
            let Some(name) = params
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                return json_response(
                    StatusCode::OK,
                    jsonrpc_error(request_id, -32602, "tools/call missing required 'name'"),
                )
                .into_response();
            };
            let known = extension
                .definitions()
                .iter()
                .any(|definition| definition.name == name);
            if !known {
                return json_response(
                    StatusCode::OK,
                    jsonrpc_error(
                        request_id,
                        -32602,
                        format!("unknown or unauthorized project tool '{name}'"),
                    ),
                )
                .into_response();
            }
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let stop = Arc::clone(&state.stop);
            let routes = Arc::clone(&state.routes);
            let wait_signal = Arc::clone(&state.wait_signal);
            let initial_wait_gen = wait_generation.load(Ordering::SeqCst);
            let cancelled = Arc::new(AtomicBool::new(false));
            let _cancel_guard = CancelOnDrop {
                cancelled: Arc::clone(&cancelled),
                wait_signal: Arc::clone(&wait_signal),
            };
            let tool_context = McpToolContext {
                extension,
                session_id,
                stop,
                cancelled,
                wait_generation,
                initial_wait_gen,
                routes,
                wait_signal,
            };
            match tokio::task::spawn_blocking(move || {
                execute_mcp_tool(&tool_context, name, arguments)
            })
            .await
            {
                Ok(result) => jsonrpc_ok(
                    request_id,
                    json!({
                        "content": [{ "type": "text", "text": result.output }],
                        "isError": !result.success,
                    }),
                ),
                Err(error) => jsonrpc_error(
                    request_id,
                    -32603,
                    format!("project tool execution failed: {error}"),
                ),
            }
        }
        other => jsonrpc_error(request_id, -32601, format!("method not found: {other}")),
    };

    json_response(StatusCode::OK, response).into_response()
}

fn notify_wait_signal(wait_signal: &(Mutex<u64>, Condvar)) {
    let mut seq = wait_signal
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *seq = seq.wrapping_add(1);
    wait_signal.1.notify_all();
}

/// Sets a cancellation flag and wakes blocked waiters when the HTTP request
/// future is dropped (for example when an interrupted ACP process closes its
/// connection mid-wait).
struct CancelOnDrop {
    cancelled: Arc<AtomicBool>,
    wait_signal: Arc<(Mutex<u64>, Condvar)>,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
        notify_wait_signal(&self.wait_signal);
    }
}

struct McpToolContext {
    extension: Arc<dyn ToolExtension>,
    session_id: AgentSessionId,
    stop: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    wait_generation: Arc<AtomicU64>,
    initial_wait_gen: u64,
    routes: Arc<RwLock<HashMap<AgentSessionId, SessionMcpRoute>>>,
    wait_signal: Arc<(Mutex<u64>, Condvar)>,
}

fn json_response(status: StatusCode, body: Value) -> impl IntoResponse {
    let bytes = serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec());
    (status, [(header::CONTENT_TYPE, "application/json")], bytes)
}

fn execute_mcp_tool(
    ctx: &McpToolContext,
    name: String,
    arguments: Value,
) -> loom_model::ToolResult {
    let call = ToolCall {
        id: ToolCallId::new(),
        name: name.clone(),
        arguments,
    };
    if name != "wait_for_project_children" {
        return ctx.extension.execute(&call);
    }
    let deadline = Instant::now() + MAX_WAIT_DURATION;
    loop {
        let observed_seq = *ctx
            .wait_signal
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = ctx.extension.execute(&call);
        if result.success
            || !result
                .output
                .contains("child tasks are still running or queued")
        {
            return result;
        }
        if ctx.stop.load(Ordering::Relaxed) {
            return loom_model::ToolResult::failure(
                &call,
                "worker is shutting down while waiting for project children",
            );
        }
        if ctx.cancelled.load(Ordering::Relaxed) {
            return loom_model::ToolResult::failure(
                &call,
                "wait cancelled because the ACP client disconnected",
            );
        }
        if ctx.wait_generation.load(Ordering::SeqCst) != ctx.initial_wait_gen {
            return loom_model::ToolResult::failure(
                &call,
                "wait cancelled because the session run was stopped or paused",
            );
        }
        if !ctx
            .routes
            .read()
            .is_ok_and(|map| map.contains_key(&ctx.session_id))
        {
            return loom_model::ToolResult::failure(
                &call,
                "session MCP route was revoked while waiting for project children",
            );
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return loom_model::ToolResult::failure(
                &call,
                "timed out waiting for project children; call list_project_children or wait_for_project_children again",
            );
        }
        let guard = ctx
            .wait_signal
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *guard == observed_seq {
            let _ = ctx
                .wait_signal
                .1
                .wait_timeout(guard, remaining.min(WAIT_POLL_INTERVAL));
        }
    }
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{InProcessBackend, InProcessConnection, ProjectAgentToolGrants};
    use loom_core::{ActionKind, WorkspaceId};
    use loom_model::{ModelId, ToolDefinition, ToolResult};
    use loom_protocol::{
        CURRENT_PROTOCOL_VERSION, ClientRequest, ControlRequest, ProjectRequest, ProjectResponse,
        RequestEnvelope, ServerResponse, SessionRequest, SessionResponse, WorkspaceRequest,
        WorkspaceResponse,
    };

    struct EchoExtension;

    impl ToolExtension for EchoExtension {
        fn definitions(&self) -> Vec<ToolDefinition> {
            vec![ToolDefinition {
                name: "echo_project".to_owned(),
                description: "Echo arguments".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "msg": { "type": "string" } },
                    "required": ["msg"]
                }),
            }]
        }

        fn action_kind(&self, _call: &ToolCall) -> Option<ActionKind> {
            Some(ActionKind::Read)
        }

        fn execute(&self, call: &ToolCall) -> ToolResult {
            let msg = call
                .arguments
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("missing");
            ToolResult::success(call, format!("echo:{msg}"))
        }
    }

    fn http_post(url: &str, token: Option<&str>, body: &Value) -> (u16, String) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let url = url.to_owned();
        let token = token.map(str::to_owned);
        let body = serde_json::to_vec(body).unwrap();
        rt.block_on(async move {
            let client = reqwest::Client::new();
            let mut req = client
                .post(url)
                .header(header::CONTENT_TYPE, "application/json")
                .body(body);
            if let Some(tok) = token {
                req = req.header(header::AUTHORIZATION, format!("Bearer {tok}"));
            }
            let resp = req.send().await.unwrap();
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap();
            (status, text)
        })
    }

    fn negotiate_all(connection: &InProcessConnection) {
        let response = connection.request(RequestEnvelope::new(ClientRequest::Control(
            ControlRequest::Negotiate {
                client_version: CURRENT_PROTOCOL_VERSION,
                capabilities: connection.backend.supported_capabilities.clone(),
            },
        )));
        assert!(response.result.is_ok(), "{:?}", response.result);
    }

    #[test]
    fn bridge_enforces_per_session_bearer_auth_and_serves_mcp_methods() {
        let bridge = AcpMcpBridge::new();
        let session_a = AgentSessionId::new();
        let session_b = AgentSessionId::new();
        let cfg_a = bridge
            .register_session(session_a, Arc::new(EchoExtension))
            .unwrap();
        let cfg_b = bridge
            .register_session(session_b, Arc::new(EchoExtension))
            .unwrap();
        assert_eq!(cfg_a.name, session_mcp_server_name(session_a));
        assert_eq!(cfg_b.name, session_mcp_server_name(session_b));
        assert_ne!(cfg_a.name, cfg_b.name);
        assert!(cfg_a.name.starts_with(&format!("{LOOM_PROJECT_MCP_NAME}-")));
        assert_ne!(cfg_a.bearer_token, cfg_b.bearer_token);
        assert!(format!("{cfg_a:?}").contains("<redacted>"));
        assert!(!format!("{cfg_a:?}").contains(&cfg_a.bearer_token));

        // Re-registering keeps the same URL and token so kept ACP processes stay connected.
        let cfg_a2 = bridge
            .register_session(session_a, Arc::new(EchoExtension))
            .unwrap();
        assert_eq!(cfg_a2.url, cfg_a.url);
        assert_eq!(cfg_a2.bearer_token, cfg_a.bearer_token);

        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-11-25" }
        });
        // Missing, wrong, or cross-session tokens are rejected with 401.
        assert_eq!(http_post(&cfg_a.url, None, &init_req).0, 401);
        assert_eq!(http_post(&cfg_a.url, Some("wrong"), &init_req).0, 401);
        assert_eq!(
            http_post(&cfg_a.url, Some(&cfg_b.bearer_token), &init_req).0,
            401
        );

        // Valid initialize -> echoes protocolVersion and advertises tools.
        let (status, text) = http_post(&cfg_a.url, Some(&cfg_a.bearer_token), &init_req);
        assert_eq!(status, 200);
        let init_resp: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(init_resp["result"]["protocolVersion"], "2025-11-25");
        assert!(init_resp["result"]["capabilities"]["tools"].is_object());

        // Notifications return 202 Accepted.
        let (status, _) = http_post(
            &cfg_a.url,
            Some(&cfg_a.bearer_token),
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}),
        );
        assert_eq!(status, 202);

        // tools/list exposes the registered extension's definitions.
        let (status, text) = http_post(
            &cfg_a.url,
            Some(&cfg_a.bearer_token),
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
        );
        assert_eq!(status, 200);
        let list_resp: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(list_resp["result"]["tools"][0]["name"], "echo_project");

        // tools/call invokes the extension and returns MCP text content.
        let (status, text) = http_post(
            &cfg_a.url,
            Some(&cfg_a.bearer_token),
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "echo_project", "arguments": { "msg": "hi" } }
            }),
        );
        assert_eq!(status, 200);
        let call_resp: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(call_resp["result"]["isError"], false);
        assert_eq!(call_resp["result"]["content"][0]["text"], "echo:hi");

        // Unknown tools are refused with JSON-RPC -32602.
        let (status, text) = http_post(
            &cfg_a.url,
            Some(&cfg_a.bearer_token),
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "unauthorized_tool", "arguments": {} }
            }),
        );
        assert_eq!(status, 200);
        let err_resp: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(err_resp["error"]["code"], -32602);

        // Unregistering immediately revokes the route.
        bridge.unregister_session(session_a);
        assert_eq!(
            http_post(&cfg_a.url, Some(&cfg_a.bearer_token), &init_req).0,
            404
        );
        bridge.shutdown();
    }

    #[test]
    fn mcp_bridge_delegates_and_lists_real_loom_sub_agents() {
        let temp =
            std::env::temp_dir().join(format!("loom-acp-mcp-subagent-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp).unwrap();
        let path = temp.join("state.sqlite");
        let backend = InProcessBackend::new_persistent(&path).unwrap();
        let connection = backend.connect();
        negotiate_all(&connection);
        let workspace_id: WorkspaceId = match connection
            .request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::CreateWorkspace {
                    name: "ACP sub-agent test".to_owned(),
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(ws)) => ws.id,
            other => panic!("unexpected workspace response: {other:?}"),
        };
        let root = match connection
            .request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::CreateAgentSessionInWorkspace {
                    workspace_id,
                    name: "ACP Manager".to_owned(),
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) => session.id,
            other => panic!("unexpected session response: {other:?}"),
        };

        let ext = backend
            .project_agent_tools(
                root,
                ModelId::new("deterministic/demo"),
                ProjectAgentToolGrants {
                    delegation: true,
                    messaging: true,
                    branch_messaging: false,
                    inspection: true,
                    child_control: true,
                    worktree: false,
                    review: false,
                    integration: false,
                },
            )
            .unwrap()
            .expect("project tools extension");
        let cfg = backend.acp_mcp.register_session(root, ext).unwrap();

        // 1. tools/list exposes delegate_project_task & list_project_children.
        let (status, text) = http_post(
            &cfg.url,
            Some(&cfg.bearer_token),
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}),
        );
        assert_eq!(status, 200);
        let list_resp: Value = serde_json::from_str(&text).unwrap();
        let tool_names: Vec<&str> = list_resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(
            tool_names.contains(&"delegate_project_task"),
            "{tool_names:?}"
        );
        assert!(
            tool_names.contains(&"list_project_children"),
            "{tool_names:?}"
        );
        assert!(
            tool_names.contains(&"send_project_agent_message"),
            "{tool_names:?}"
        );
        // Unauthorized tools (worktree=false) must NOT be exposed.
        assert!(!tool_names.contains(&"delegate_project_code_task"));

        // 2. tools/call delegate_project_task creates a real Loom sub-agent!
        let (status, text) = http_post(
            &cfg.url,
            Some(&cfg.bearer_token),
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "delegate_project_task",
                    "arguments": {
                        "child_name": "ACP Researcher",
                        "intent": "Summarize the project state",
                        "model_id": "deterministic/demo"
                    }
                }
            }),
        );
        assert_eq!(status, 200);
        let delegate_resp: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(delegate_resp["result"]["isError"], false, "{delegate_resp}");
        let delegate_out: Value = serde_json::from_str(
            delegate_resp["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        let task_id = delegate_out["task_id"].as_str().unwrap().to_owned();

        // 3. Verify the child exists in Loom's real project snapshot.
        let snapshot = match connection
            .request(RequestEnvelope::new(ClientRequest::Project(
                ProjectRequest::GetProjectSnapshotForSession { session_id: root },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Project(ProjectResponse::ProjectSnapshot(snap)) => snap,
            other => panic!("unexpected snapshot response: {other:?}"),
        };
        assert_eq!(snapshot.agents.len(), 2);
        assert!(
            snapshot
                .tasks
                .iter()
                .any(|task| task.task_id.to_string() == task_id
                    && task.child_name == "ACP Researcher")
        );

        // 4. tools/call wait_for_project_children polls until the deterministic
        //    child finishes and returns its result.
        let (status, text) = http_post(
            &cfg.url,
            Some(&cfg.bearer_token),
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "wait_for_project_children",
                    "arguments": { "task_ids": [task_id] }
                }
            }),
        );
        assert_eq!(status, 200);
        let wait_resp: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(wait_resp["result"]["isError"], false, "{wait_resp}");
        let wait_out: Value =
            serde_json::from_str(wait_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(wait_out["return_ready"], true);

        // 5. Archiving the root session revokes its MCP route.
        let _ = connection.request(RequestEnvelope::new(ClientRequest::Session(
            SessionRequest::ArchiveAgentSession { session_id: root },
        )));
        assert_eq!(
            http_post(
                &cfg.url,
                Some(&cfg.bearer_token),
                &json!({"jsonrpc": "2.0", "id": 4, "method": "ping", "params": {}})
            )
            .0,
            404
        );

        drop(connection);
        backend.shutdown().unwrap();
        drop(backend);
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[cfg(unix)]
    #[test]
    fn antigravity_run_receives_mcp_bridge_and_spawns_real_loom_sub_agent() {
        use std::os::unix::fs::PermissionsExt;

        let temp =
            std::env::temp_dir().join(format!("loom-acp-e2e-subagent-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp).unwrap();
        let script = temp.join("agy");
        let script_body = r#"#!/usr/bin/env python3
import json, sys, urllib.request

if sys.argv[1:] == ["--version"]:
    sys.stdout.write("1.6.1\n")
    sys.exit(0)
if sys.argv[1:] == ["usage"]:
    sys.exit(1)

mcp_url = None
mcp_auth = None
for line in sys.stdin:
    m = json.loads(line)
    meth, i = m.get("method"), m.get("id")
    if meth == "initialize":
        out = {
            "jsonrpc": "2.0",
            "id": i,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "mcpCapabilities": {"http": True},
                },
                "authMethods": [],
            },
        }
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
    elif meth in ("session/new", "session/load"):
        servers = m.get("params", {}).get("mcpServers", [])
        if servers:
            mcp_url = servers[0].get("url")
            headers = servers[0].get("headers", [])
            for h in headers:
                if h.get("name", "").lower() == "authorization":
                    mcp_auth = h.get("value")
        out = {
            "jsonrpc": "2.0",
            "id": i,
            "result": {
                "sessionId": "acp-e2e-1",
                "models": {"currentModelId": "default", "availableModels": []},
            },
        }
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
    elif meth == "session/prompt":
        assert mcp_url and mcp_auth, "expected loom-project MCP server in session/new"
        call_body = json.dumps({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": {
                "name": "delegate_project_task",
                "arguments": {
                    "child_name": "E2E Child",
                    "intent": "Do bounded work",
                    "model_id": "deterministic/demo",
                },
            },
        }).encode("utf-8")
        req = urllib.request.Request(
            mcp_url,
            data=call_body,
            headers={"Content-Type": "application/json", "Authorization": mcp_auth},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=10) as resp:
            tool_resp = json.loads(resp.read().decode("utf-8"))
        assert tool_resp["result"]["isError"] is False, tool_resp
        task_info = json.loads(tool_resp["result"]["content"][0]["text"])
        text = f"Delegated {task_info['task_id']}"
        sys.stdout.write(json.dumps({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-e2e-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": text},
                },
            },
        }) + "\n")
        sys.stdout.write(json.dumps({
            "jsonrpc": "2.0",
            "id": i,
            "result": {"stopReason": "end_turn"},
        }) + "\n")
        sys.stdout.flush()
"#;
        std::fs::write(&script, script_body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let registry = loom_providers::ProviderRegistry::demo();
        registry
            .register(loom_model::ProviderConfig::antigravity(
                script.to_string_lossy().as_ref(),
            ))
            .unwrap();
        let path = temp.join("state.sqlite");
        let backend = InProcessBackend::with_provider_registry_persistent(registry, &path).unwrap();
        let connection = backend.connect();
        negotiate_all(&connection);
        let workspace_id = match connection
            .request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::CreateWorkspace {
                    name: "ACP E2E".to_owned(),
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(ws)) => ws.id,
            other => panic!("unexpected workspace response: {other:?}"),
        };
        let root = match connection
            .request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::CreateAgentSessionInWorkspace {
                    workspace_id,
                    name: "ACP E2E Manager".to_owned(),
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) => session.id,
            other => panic!("unexpected session response: {other:?}"),
        };
        let model = ModelId::for_provider(
            &loom_model::ProviderId::new(loom_model::ANTIGRAVITY_PROVIDER_ID),
            &ModelId::new(loom_model::ANTIGRAVITY_DEFAULT_MODEL),
        );
        let run_id = match connection
            .request(RequestEnvelope::new(ClientRequest::Run(
                loom_protocol::RunRequest::StartSessionAgentRun {
                    session_id: root,
                    task: "Delegate a task to a Loom sub-agent".to_owned(),
                    model,
                    system_instructions: None,
                    repository_instructions: None,
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Run(loom_protocol::RunResponse::AgentRunStarted(run)) => run.id,
            other => panic!("unexpected start run response: {other:?}"),
        };

        // Wait for the Antigravity manager turn to complete.
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let run = match connection
                .request(RequestEnvelope::new(ClientRequest::Run(
                    loom_protocol::RunRequest::GetAgentRun { run_id },
                )))
                .result
                .unwrap()
            {
                ServerResponse::Run(loom_protocol::RunResponse::AgentRun(run)) => run,
                other => panic!("unexpected run response: {other:?}"),
            };
            if matches!(
                run.state,
                loom_protocol::AgentRunState::Completed
                    | loom_protocol::AgentRunState::Failed
                    | loom_protocol::AgentRunState::Cancelled
            ) {
                assert_eq!(
                    run.state,
                    loom_protocol::AgentRunState::Completed,
                    "{run:?}"
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for ACP run: {run:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }

        // The fake `agy` process delegated a real Loom sub-agent via MCP!
        let snapshot = match connection
            .request(RequestEnvelope::new(ClientRequest::Project(
                ProjectRequest::GetProjectSnapshotForSession { session_id: root },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Project(ProjectResponse::ProjectSnapshot(snap)) => snap,
            other => panic!("unexpected snapshot response: {other:?}"),
        };
        assert_eq!(snapshot.agents.len(), 2, "{snapshot:?}");
        assert!(
            snapshot
                .tasks
                .iter()
                .any(|task| task.child_name == "E2E Child"),
            "{snapshot:?}"
        );

        drop(connection);
        backend.shutdown().unwrap();
        drop(backend);
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn wait_for_project_children_stops_polling_when_session_wait_is_cancelled() {
        use std::sync::atomic::AtomicUsize;

        struct AlwaysRunningWait {
            calls: Arc<AtomicUsize>,
        }

        impl ToolExtension for AlwaysRunningWait {
            fn definitions(&self) -> Vec<ToolDefinition> {
                vec![ToolDefinition {
                    name: "wait_for_project_children".to_owned(),
                    description: "Always reports running".to_owned(),
                    input_schema: json!({"type": "object"}),
                }]
            }

            fn action_kind(&self, _call: &ToolCall) -> Option<ActionKind> {
                Some(ActionKind::Read)
            }

            fn execute(&self, call: &ToolCall) -> ToolResult {
                self.calls.fetch_add(1, Ordering::SeqCst);
                ToolResult::failure(
                    call,
                    "child tasks are still running or queued; retry through the durable wait continuation",
                )
            }
        }

        let bridge = Arc::new(AcpMcpBridge::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let session = AgentSessionId::new();
        let cfg = bridge
            .register_session(
                session,
                Arc::new(AlwaysRunningWait {
                    calls: Arc::clone(&calls),
                }),
            )
            .unwrap();

        let bridge_cancel = Arc::clone(&bridge);
        let calls_cancel = Arc::clone(&calls);
        let cancel_thread = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while calls_cancel.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            bridge_cancel.cancel_session_waits(session);
        });

        let (status, text) = http_post(
            &cfg.url,
            Some(&cfg.bearer_token),
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "wait_for_project_children", "arguments": {} }
            }),
        );
        cancel_thread.join().unwrap();
        assert_eq!(status, 200);
        let resp: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(resp["result"]["isError"], true, "{resp}");
        assert!(
            resp["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .contains("stopped or paused"),
            "{resp}"
        );
        let after_cancel = calls.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(450));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            after_cancel,
            "wait polling kept running after session wait was cancelled"
        );
        bridge.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn switching_from_non_acp_model_to_antigravity_registers_mcp_bridge() {
        use std::os::unix::fs::PermissionsExt;

        let temp =
            std::env::temp_dir().join(format!("loom-acp-model-switch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp).unwrap();
        let script = temp.join("agy");
        let script_body = r#"#!/usr/bin/env python3
import json, sys, urllib.request

if sys.argv[1:] == ["--version"]:
    sys.stdout.write("1.6.1\n")
    sys.exit(0)
if sys.argv[1:] == ["usage"]:
    sys.exit(1)

mcp_url = None
mcp_auth = None
for line in sys.stdin:
    m = json.loads(line)
    meth, i = m.get("method"), m.get("id")
    if meth == "initialize":
        sys.stdout.write(json.dumps({
            "jsonrpc": "2.0",
            "id": i,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": True, "mcpCapabilities": {"http": True}},
                "authMethods": [],
            },
        }) + "\n")
        sys.stdout.flush()
    elif meth in ("session/new", "session/load"):
        servers = m.get("params", {}).get("mcpServers", [])
        if servers:
            mcp_url = servers[0].get("url")
            for h in servers[0].get("headers", []):
                if h.get("name", "").lower() == "authorization":
                    mcp_auth = h.get("value")
        sys.stdout.write(json.dumps({
            "jsonrpc": "2.0",
            "id": i,
            "result": {"sessionId": "acp-switch-1", "models": {"currentModelId": "default", "availableModels": []}},
        }) + "\n")
        sys.stdout.flush()
    elif meth == "session/prompt":
        assert mcp_url and mcp_auth, "expected MCP server after switching to Antigravity"
        call_body = json.dumps({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "tools/call",
            "params": {
                "name": "delegate_project_task",
                "arguments": {
                    "child_name": "Switched Child",
                    "intent": "Work delegated after model switch",
                    "model_id": "deterministic/demo",
                },
            },
        }).encode("utf-8")
        req = urllib.request.Request(
            mcp_url,
            data=call_body,
            headers={"Content-Type": "application/json", "Authorization": mcp_auth},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=10) as resp:
            tool_resp = json.loads(resp.read().decode("utf-8"))
        assert tool_resp["result"]["isError"] is False, tool_resp
        sys.stdout.write(json.dumps({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-switch-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "Delegated after switch"},
                },
            },
        }) + "\n")
        sys.stdout.write(json.dumps({
            "jsonrpc": "2.0",
            "id": i,
            "result": {"stopReason": "end_turn"},
        }) + "\n")
        sys.stdout.flush()
"#;
        std::fs::write(&script, script_body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let registry = loom_providers::ProviderRegistry::demo();
        registry
            .register(loom_model::ProviderConfig::antigravity(
                script.to_string_lossy().as_ref(),
            ))
            .unwrap();
        let path = temp.join("state.sqlite");
        let backend = InProcessBackend::with_provider_registry_persistent(registry, &path).unwrap();
        let connection = backend.connect();
        negotiate_all(&connection);
        let workspace_id = match connection
            .request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::CreateWorkspace {
                    name: "Switch".to_owned(),
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(ws)) => ws.id,
            other => panic!("unexpected workspace response: {other:?}"),
        };
        let root = match connection
            .request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::CreateAgentSessionInWorkspace {
                    workspace_id,
                    name: "Switch Manager".to_owned(),
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) => session.id,
            other => panic!("unexpected session response: {other:?}"),
        };

        // 1. Start the run on a non-ACP model (deterministic/demo).
        let run = match connection
            .request(RequestEnvelope::new(ClientRequest::Run(
                loom_protocol::RunRequest::StartSessionAgentRun {
                    session_id: root,
                    task: "Initial native turn".to_owned(),
                    model: ModelId::new("deterministic/demo"),
                    system_instructions: None,
                    repository_instructions: None,
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Run(loom_protocol::RunResponse::AgentRunStarted(run)) => run,
            other => panic!("unexpected start run response: {other:?}"),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let completed = loop {
            let snap = match connection
                .request(RequestEnvelope::new(ClientRequest::Run(
                    loom_protocol::RunRequest::GetAgentRun { run_id: run.id },
                )))
                .result
                .unwrap()
            {
                ServerResponse::Run(loom_protocol::RunResponse::AgentRun(snap)) => snap,
                other => panic!("unexpected run response: {other:?}"),
            };
            let idle = backend
                .runs()
                .unwrap()
                .get(&run.id)
                .is_none_or(|handle| !handle.is_running());
            if snap.state == loom_protocol::AgentRunState::Completed && idle {
                break snap;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for demo run: {snap:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        };
        assert!(
            backend.acp_mcp.server_config_for_session(root).is_none(),
            "non-ACP run should not have registered an MCP route yet"
        );

        // 2. Switch the run's model to Antigravity and send a follow-up turn.
        let agy_model = ModelId::for_provider(
            &loom_model::ProviderId::new(loom_model::ANTIGRAVITY_PROVIDER_ID),
            &ModelId::new(loom_model::ANTIGRAVITY_DEFAULT_MODEL),
        );
        let switched = match connection
            .request(RequestEnvelope::new(ClientRequest::Run(
                loom_protocol::RunRequest::SetAgentRunModel {
                    run_id: completed.id,
                    model: agy_model,
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Run(loom_protocol::RunResponse::AgentRun(snap)) => snap,
            other => panic!("unexpected set model response: {other:?}"),
        };
        assert!(
            backend.acp_mcp.server_config_for_session(root).is_some(),
            "switching to Antigravity must lazily register the session MCP route"
        );

        let sent = match connection
            .request(RequestEnvelope::new(ClientRequest::Run(
                loom_protocol::RunRequest::SendAgentMessage {
                    run_id: switched.id,
                    attempt_id: switched.attempt_id,
                    expected_control_revision: switched.control_revision,
                    message: "Now delegate via MCP".to_owned(),
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Run(loom_protocol::RunResponse::AgentRun(snap)) => snap,
            other => panic!("unexpected send message response: {other:?}"),
        };

        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let snap = match connection
                .request(RequestEnvelope::new(ClientRequest::Run(
                    loom_protocol::RunRequest::GetAgentRun { run_id: sent.id },
                )))
                .result
                .unwrap()
            {
                ServerResponse::Run(loom_protocol::RunResponse::AgentRun(snap)) => snap,
                other => panic!("unexpected run response: {other:?}"),
            };
            if matches!(
                snap.state,
                loom_protocol::AgentRunState::Completed
                    | loom_protocol::AgentRunState::Failed
                    | loom_protocol::AgentRunState::Cancelled
            ) {
                assert_eq!(
                    snap.state,
                    loom_protocol::AgentRunState::Completed,
                    "{snap:?}"
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for switched ACP run: {snap:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }

        let snapshot = match connection
            .request(RequestEnvelope::new(ClientRequest::Project(
                ProjectRequest::GetProjectSnapshotForSession { session_id: root },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Project(ProjectResponse::ProjectSnapshot(snap)) => snap,
            other => panic!("unexpected snapshot response: {other:?}"),
        };
        assert!(
            snapshot
                .tasks
                .iter()
                .any(|task| task.child_name == "Switched Child"),
            "{snapshot:?}"
        );

        drop(connection);
        backend.shutdown().unwrap();
        drop(backend);
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn empty_grants_do_not_register_mcp_server_and_stale_false_grants_upgrade_for_acp() {
        let temp = std::env::temp_dir().join(format!(
            "loom-acp-mcp-grant-upgrade-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&temp).unwrap();
        let path = temp.join("state.sqlite");
        let registry = loom_providers::ProviderRegistry::demo();
        registry
            .register(loom_model::ProviderConfig::antigravity("agy"))
            .unwrap();
        let backend = InProcessBackend::with_provider_registry_persistent(registry, &path).unwrap();
        let connection = backend.connect();
        negotiate_all(&connection);

        let workspace_id = match connection
            .request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::CreateWorkspace {
                    name: "Grant Upgrade".to_owned(),
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(ws)) => ws.id,
            other => panic!("unexpected workspace response: {other:?}"),
        };
        let root = match connection
            .request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::CreateAgentSessionInWorkspace {
                    workspace_id,
                    name: "Legacy Agy Manager".to_owned(),
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) => session.id,
            other => panic!("unexpected session response: {other:?}"),
        };
        let model = ModelId::for_provider(
            &loom_model::ProviderId::new(loom_model::ANTIGRAVITY_PROVIDER_ID),
            &ModelId::new(loom_model::ANTIGRAVITY_DEFAULT_MODEL),
        );
        let mut provider = backend
            .providers
            .create_provider_for_session(root, &model, 0, None)
            .unwrap();
        assert!(provider.supports_mcp_project_tools());

        // 1. All-false grants produce zero tool definitions and must NOT
        // register an empty MCP server on the bridge.
        let workspace = backend.restore_session_filesystem(root).unwrap();
        let tools = loom_tools::ToolExecutor::new_with_workspace(workspace);
        let _ = backend
            .with_project_agent_tools_for_provider(
                tools,
                provider.as_mut(),
                root,
                model.clone(),
                ProjectAgentToolGrants::default(),
            )
            .unwrap();
        assert!(
            backend.acp_mcp.server_config_for_session(root).is_none(),
            "empty project grants must not register a zero-tool MCP route"
        );

        // 2. Re-deriving grants for a legacy all-false persisted run upgrades
        // the root manager to its permitted capabilities while respecting
        // narrower allowed_capabilities sets.
        let upgraded = backend
            .effective_project_agent_tool_grants(
                root,
                ProjectAgentToolGrants::default(),
                &backend.supported_capabilities,
                provider.as_ref(),
            )
            .unwrap();
        assert!(upgraded.delegation);
        assert!(upgraded.worktree);
        assert!(upgraded.messaging);
        assert!(upgraded.inspection);
        assert!(upgraded.review);
        assert!(upgraded.integration);

        let read_only_caps =
            loom_core::CapabilitySet::from_iter([loom_core::Capability::ReadProject]);
        let restricted = backend
            .effective_project_agent_tool_grants(
                root,
                ProjectAgentToolGrants::default(),
                &read_only_caps,
                provider.as_ref(),
            )
            .unwrap();
        assert!(restricted.inspection);
        assert!(!restricted.delegation);
        assert!(!restricted.worktree);

        // 3. Binding with upgraded grants registers a per-session MCP server
        // with non-empty tools.
        let workspace = backend.restore_session_filesystem(root).unwrap();
        let tools = loom_tools::ToolExecutor::new_with_workspace(workspace);
        let _ = backend
            .with_project_agent_tools_for_provider(tools, provider.as_mut(), root, model, upgraded)
            .unwrap();
        let cfg = backend
            .acp_mcp
            .server_config_for_session(root)
            .expect("upgraded grants should register an MCP route");
        assert_eq!(cfg.name, session_mcp_server_name(root));
        let (status, text) = http_post(
            &cfg.url,
            Some(&cfg.bearer_token),
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}),
        );
        assert_eq!(status, 200);
        let list_resp: Value = serde_json::from_str(&text).unwrap();
        let names: Vec<&str> = list_resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(names.contains(&"delegate_project_task"), "{names:?}");
        assert!(names.contains(&"delegate_project_code_task"), "{names:?}");

        drop(connection);
        backend.shutdown().unwrap();
        drop(backend);
        let _ = std::fs::remove_dir_all(&temp);
    }
}
