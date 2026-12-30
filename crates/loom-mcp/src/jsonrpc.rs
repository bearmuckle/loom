//! The minimal JSON-RPC 2.0 / MCP message handling shared by both transports.

use serde_json::{Value, json};

use crate::config::AppState;
use crate::{resources, tools};

/// MCP protocol versions this server speaks; the client's requested version is
/// echoed when it is one of these.
pub const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-11-25"];

/// A JSON-RPC error, with the code the MCP transport reports.
#[derive(Debug)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(-32600, message)
    }

    pub fn method_not_found() -> Self {
        Self::new(-32601, "method not found")
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(-32602, message)
    }

    pub fn server(message: impl Into<String>) -> Self {
        Self::new(-32000, message)
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// The MCP session one JSON-RPC message arrived on.
///
/// The session is what ties a request to a server-to-client stream, which is
/// the only way a notification reaches a client. A message that arrives on a
/// `POST /mcp` without an `Mcp-Session-Id` has no session, so it can call every
/// tool and read every resource but cannot follow one.
#[derive(Clone, Debug, Default)]
pub struct ClientContext {
    pub session_id: Option<String>,
}

impl ClientContext {
    /// A message that arrived without an MCP session.
    pub fn anonymous() -> Self {
        Self::default()
    }

    /// A message that arrived on the named MCP session.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: Some(session_id.into()),
        }
    }
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_error(id: Value, error: &RpcError) -> Value {
    let mut object = json!({ "code": error.code, "message": error.message });
    if let Some(data) = &error.data {
        object["data"] = data.clone();
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": object })
}

/// Handles one parsed JSON-RPC message without an MCP session. `None` means the
/// message was a valid notification and produced no response; a malformed
/// message always produces an error so it is never mistaken for an acknowledged
/// notification.
pub async fn handle_message(state: &AppState, message: &Value) -> Option<Value> {
    handle_message_with(state, &ClientContext::anonymous(), message).await
}

/// Handles one parsed JSON-RPC message that arrived on `client`, which is the
/// MCP session whose server-to-client stream carries its notifications.
pub async fn handle_message_with(
    state: &AppState,
    client: &ClientContext,
    message: &Value,
) -> Option<Value> {
    if let Err(reason) = validate_message(message) {
        return Some(rpc_error(
            error_id(message),
            &RpcError::invalid_request(reason),
        ));
    }
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return Some(rpc_error(
            error_id(message),
            &RpcError::invalid_request("message must declare a string method"),
        ));
    };
    let Some(id) = message.get("id").cloned() else {
        // Notifications: acknowledged and ignored.
        return None;
    };
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let response = match dispatch(state, client, method, &params).await {
        Ok(result) => rpc_result(id, result),
        Err(error) => rpc_error(id, &error),
    };
    Some(response)
}

fn validate_message(message: &Value) -> Result<(), &'static str> {
    if !message.is_object() {
        return Err("message must be a JSON object");
    }
    let Some(Value::String(version)) = message.get("jsonrpc") else {
        return Err("message must declare \"jsonrpc\": \"2.0\"");
    };
    if version != "2.0" {
        return Err("message must declare \"jsonrpc\": \"2.0\"");
    }
    match message.get("method") {
        Some(Value::String(method)) if !method.is_empty() => {}
        Some(Value::String(_)) => return Err("method must not be empty"),
        Some(_) => return Err("method must be a string"),
        None => return Err("message has no method"),
    }
    if let Some(params) = message.get("params")
        && !params.is_object()
        && !params.is_array()
    {
        return Err("params must be an object or array");
    }
    if let Some(id) = message.get("id") {
        match id {
            Value::String(_) | Value::Number(_) => {}
            _ => return Err("id must be a string or number"),
        }
    }
    Ok(())
}

fn error_id(message: &Value) -> Value {
    match message.get("id") {
        Some(id @ (Value::String(_) | Value::Number(_))) => id.clone(),
        _ => Value::Null,
    }
}

async fn dispatch(
    state: &AppState,
    client: &ClientContext,
    method: &str,
    params: &Value,
) -> Result<Value, RpcError> {
    match method {
        "initialize" => initialize(params),
        "ping" => Ok(json!({})),
        "logging/setLevel" => logging_set_level(state, client, params),
        "tools/list" => Ok(tools_list(state)),
        "tools/call" => tools::call_tool(state, params).await,
        "resources/list" => Ok(json!({ "resources": resources::resources_list() })),
        "resources/templates/list" => {
            Ok(json!({ "resourceTemplates": resources::resource_templates() }))
        }
        "resources/read" => resources::read_resource(state, params).await,
        "resources/subscribe" => resources::subscribe(state, client, params).await,
        "resources/unsubscribe" => resources::unsubscribe(state, client, params).await,
        _ => Err(RpcError::method_not_found()),
    }
}

/// Records the minimum logging level the client asked for, so a client that
/// wants only errors still receives the ones a watcher reports.
fn logging_set_level(
    state: &AppState,
    client: &ClientContext,
    params: &Value,
) -> Result<Value, RpcError> {
    let level = params
        .get("level")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("logging/setLevel requires a 'level'"))?;
    if crate::notify::severity_of(level).is_none() {
        return Err(RpcError::invalid_params(format!(
            "unknown logging level '{level}'"
        )));
    }
    if let Some(client_id) = client.session_id.as_deref() {
        state.hub.set_level(client_id, level);
    }
    Ok(json!({}))
}

fn initialize(params: &Value) -> Result<Value, RpcError> {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("initialize requires a protocolVersion string"))?;
    if !PROTOCOL_VERSIONS.contains(&requested) {
        return Err(RpcError::invalid_params(format!(
            "unsupported protocol version '{requested}'; supported versions: {}",
            PROTOCOL_VERSIONS.join(", ")
        )));
    }
    Ok(json!({
        "protocolVersion": requested,
        "capabilities": {
            "tools": { "listChanged": false },
            // Sessions are followed by subscribing to their events resource, so
            // `resources/subscribe` is how a client asks for notifications.
            "resources": { "subscribe": true, "listChanged": false },
            "logging": {},
        },
        "serverInfo": {
            "name": "loom-mcp",
            "version": env!("CARGO_PKG_VERSION"),
        },
    }))
}

fn tools_list(state: &AppState) -> Value {
    let tools = tools::tool_specs()
        .into_iter()
        .filter(|spec| tools::tool_allowed(spec.name, &state.config))
        .map(|spec| spec.to_json())
        .collect::<Vec<_>>();
    json!({ "tools": tools })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Secret};

    fn state(read_only: bool, allow_mutating: bool) -> AppState {
        AppState::new(Config {
            connect: "ws://127.0.0.1:1/ws".to_owned(),
            token: Secret::new("token".to_owned()).unwrap(),
            ca_file: None,
            allow_insecure_remote: false,
            max_frame_bytes: None,
            bind: "127.0.0.1:8766".parse().unwrap(),
            tls: None,
            read_only,
            allow_mutating,
            allowed_hosts: Vec::new(),
        })
    }

    #[tokio::test]
    async fn initialize_echoes_a_supported_version() {
        let state = state(false, false);
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-06-18" },
        });
        let response = handle_message(&state, &request).await.unwrap();
        assert_eq!(response["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(response["result"]["serverInfo"]["name"], "loom-mcp");

        let unsupported = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "initialize",
            "params": { "protocolVersion": "1999-01-01" },
        });
        let response = handle_message(&state, &unsupported).await.unwrap();
        assert!(
            response["error"]["message"]
                .as_str()
                .unwrap()
                .contains("unsupported protocol version")
        );

        let missing = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "initialize",
            "params": {},
        });
        let response = handle_message(&state, &missing).await.unwrap();
        assert_eq!(response["error"]["code"], -32602);
    }

    #[test]
    fn tools_list_hides_mutating_tools_until_opt_in() {
        let names = |state: &AppState| {
            tools_list(state)["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| tool["name"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&state(false, true)),
            vec![
                "ls",
                "status",
                "doctor",
                "wait",
                "result",
                "project_tree",
                "project_worktrees",
                "run",
                "project_create_sub_project",
                "send",
                "approve",
                "deny",
                "archive",
                "models_list",
                "providers_list",
                "copilot_login_start",
                "copilot_login_status",
            ]
        );
        let read_only_names = vec![
            "ls",
            "status",
            "doctor",
            "wait",
            "result",
            "project_tree",
            "project_worktrees",
            "models_list",
            "providers_list",
        ];
        assert_eq!(names(&state(false, false)), read_only_names);
        assert_eq!(names(&state(true, true)), read_only_names);
    }

    #[test]
    fn every_declared_tool_has_a_mapping_and_a_known_hint() {
        let specs = tools_list(&state(false, true));
        for tool in specs["tools"].as_array().unwrap() {
            let name = tool["name"].as_str().unwrap();
            if let Err(error) = crate::tools::tool_argv(name, &json!({})) {
                assert!(!error.contains("unknown tool"), "{name}: {error}");
            }
            let hinted = tool["annotations"]["readOnlyHint"] == true
                || tool["annotations"]["destructiveHint"] == true;
            assert!(hinted, "{name} must declare one hint: {tool}");
            let serialized = tool.to_string();
            for forbidden in ["api_key", "access_token", "ConfigureGitHubCopilot"] {
                assert!(!serialized.contains(forbidden), "{name}: {serialized}");
            }
        }
    }

    #[tokio::test]
    async fn initialize_advertises_subscriptions_and_logging() {
        let state = state(false, false);
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-06-18" },
        });
        let response = handle_message(&state, &request).await.unwrap();
        assert_eq!(
            response["result"]["capabilities"]["resources"]["subscribe"],
            true
        );
        assert!(response["result"]["capabilities"]["logging"].is_object());
    }

    #[tokio::test]
    async fn following_a_session_needs_an_mcp_session() {
        let state = state(false, false);
        let subscribe = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "resources/subscribe",
            "params": { "uri": "loom://sessions/08bb3935/events" },
        });
        let anonymous = handle_message(&state, &subscribe).await.unwrap();
        assert_eq!(anonymous["error"]["code"], -32602);
        assert!(
            anonymous["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Mcp-Session-Id"),
            "{anonymous}"
        );

        // A named session with no attached stream cannot follow anything either:
        // the notification would have nowhere to go.
        let client = ClientContext::new("session-1");
        let no_stream = handle_message_with(&state, &client, &subscribe)
            .await
            .unwrap();
        assert_eq!(no_stream["error"]["code"], -32000);
        assert!(
            no_stream["error"]["message"]
                .as_str()
                .unwrap()
                .contains("GET /mcp"),
            "{no_stream}"
        );

        let bad_uri = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "resources/subscribe",
            "params": { "uri": "loom://sessions/08bb3935/peek" },
        });
        let rejected = handle_message_with(&state, &client, &bad_uri)
            .await
            .unwrap();
        assert_eq!(rejected["error"]["code"], -32602);

        // Unsubscribing is idempotent, and the level a client asks for is kept.
        let unsubscribe = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "resources/unsubscribe",
            "params": { "uri": "loom://sessions/08bb3935/events" },
        });
        let unsubscribed = handle_message_with(&state, &client, &unsubscribe)
            .await
            .unwrap();
        assert_eq!(unsubscribed["result"], json!({}));

        let level = json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "logging/setLevel",
            "params": { "level": "error" },
        });
        assert_eq!(
            handle_message_with(&state, &client, &level).await.unwrap()["result"],
            json!({})
        );
        let bogus = json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "logging/setLevel",
            "params": { "level": "loud" },
        });
        assert_eq!(
            handle_message_with(&state, &client, &bogus).await.unwrap()["error"]["code"],
            -32602
        );
    }

    #[tokio::test]
    async fn notifications_are_acknowledged_and_unknown_methods_error() {
        let state = state(false, false);
        let notification = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(handle_message(&state, &notification).await.is_none());

        let unknown = json!({ "jsonrpc": "2.0", "id": 3, "method": "bogus" });
        let response = handle_message(&state, &unknown).await.unwrap();
        assert_eq!(response["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn malformed_messages_return_invalid_request_errors() {
        let state = state(false, false);
        for (message, expected_id) in [
            (json!(123), Value::Null),
            (json!({}), Value::Null),
            (json!([]), Value::Null),
            (json!({ "id": 1, "method": "ping" }), json!(1)),
            (
                json!({ "jsonrpc": "2.0", "method": "ping", "params": 7 }),
                Value::Null,
            ),
            (
                json!({ "jsonrpc": "2.0", "id": {}, "method": "ping" }),
                Value::Null,
            ),
        ] {
            let response = handle_message(&state, &message)
                .await
                .expect("a malformed message still gets a response");
            assert_eq!(response["error"]["code"], -32600, "{message}");
            assert_eq!(response["id"], expected_id, "{message}");
        }
    }
}
