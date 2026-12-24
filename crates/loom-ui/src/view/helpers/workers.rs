use super::*;

/// The stage a failed transport belongs to.
///
/// An SSH worker fails while Loom provisions the host or opens the tunnel, not
/// while it opens a WebSocket, so the reason `ssh` gave is reported instead of
/// the WebSocket-oriented wording.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn transport_failure_stage(url: &str) -> WorkerConnectionStage {
    if crate::ssh_worker::is_ssh_url(url) {
        WorkerConnectionStage::SshProvision
    } else {
        WorkerConnectionStage::Transport
    }
}

pub(crate) fn worker_connection_failure_detail(
    stage: WorkerConnectionStage,
    error: &LoomError,
    secret: Option<&str>,
) -> String {
    let lower_message = error.message.to_ascii_lowercase();
    if stage == WorkerConnectionStage::LocalProvision {
        // The installer says which step failed and why; keep that instead of
        // rewriting it as a WebSocket problem.
        let detail = redact_secret(&error.message, secret.unwrap_or_default());
        return format!(
            "Installing a worker on this machine failed: {}",
            detail
                .chars()
                .filter(|character| !character.is_control())
                .take(240)
                .collect::<String>()
        );
    }
    if stage == WorkerConnectionStage::SshProvision {
        // `loom-local` already says which step failed, why, and what to do
        // about it; keep that instead of rewriting it as a WebSocket problem.
        let detail = redact_secret(&error.message, secret.unwrap_or_default());
        return format!(
            "SSH worker setup failed: {}",
            detail
                .chars()
                .filter(|character| !character.is_control())
                .take(240)
                .collect::<String>()
        );
    }
    if stage == WorkerConnectionStage::CredentialSave {
        let detail = redact_secret(&error.message, secret.unwrap_or_default());
        return format!(
            "Connected for this session, but could not save reconnect credentials securely: {}. Re-enter the URL and token after restart.",
            detail
                .chars()
                .filter(|character| !character.is_control())
                .take(240)
                .collect::<String>()
        );
    }
    if stage == WorkerConnectionStage::BootstrapSave {
        let detail = redact_secret(&error.message, secret.unwrap_or_default());
        return format!(
            "Connected for this session, but the browser could not save its bootstrap connection: {}. The worker must be opened again manually after restart.",
            detail
                .chars()
                .filter(|character| !character.is_control())
                .take(240)
                .collect::<String>()
        );
    }
    if stage == WorkerConnectionStage::CredentialRead {
        return "Could not read this worker's saved credential from the OS credential store. Re-enter its URL and access token.".to_owned();
    }
    if stage == WorkerConnectionStage::InputValidation {
        return "Enter the worker URL, for example ws://127.0.0.1:8765/ws.".to_owned();
    }
    if matches!(
        error.code,
        ErrorCode::AuthenticationFailed
            | ErrorCode::AuthenticationRequired
            | ErrorCode::AuthorizationDenied
    ) {
        return "The worker denied authentication. Check the access token and the worker's authentication configuration.".to_owned();
    }
    if error.code == ErrorCode::RequestCancelled {
        return match stage {
            WorkerConnectionStage::Transport | WorkerConnectionStage::Negotiation => {
                "The worker closed the connection before negotiation completed. Check that it is running, the URL is correct, and the access token is valid."
                    .to_owned()
            }
            _ => "The worker closed the connection before returning status. Check that it is running and reachable, then retry.".to_owned(),
        };
    }
    if stage == WorkerConnectionStage::Transport
        && error.code == ErrorCode::InvalidRequest
        && lower_message.contains("bearer token")
    {
        return "The access token contains unsupported characters. Verify the token value and retry."
            .to_owned();
    }
    if stage == WorkerConnectionStage::Transport && error.code == ErrorCode::InvalidRequest {
        return "Invalid worker URL. Use a ws:// or wss:// WebSocket URL with the worker's WebSocket path.".to_owned();
    }
    if error.code == ErrorCode::DeadlineExceeded
        || lower_message.contains("timed out")
        || lower_message.contains("timeout")
    {
        return "The connection timed out. Check that the worker is reachable and retry."
            .to_owned();
    }
    if lower_message.contains("connection refused")
        || lower_message.contains("actively refused")
        || lower_message.contains("os error 111")
    {
        return "The worker refused the connection. Check that its server is running and the URL and port are correct.".to_owned();
    }
    match stage {
        #[cfg(target_family = "wasm")]
        WorkerConnectionStage::Bootstrap => {
            let detail = redact_secret(&error.message, secret.unwrap_or_default());
            format!(
                "Connected to the worker, but could not open its workspace: {}",
                detail
                    .chars()
                    .filter(|character| !character.is_control())
                    .take(240)
                    .collect::<String>()
            )
        }
        WorkerConnectionStage::Transport => {
            "Could not connect to the worker. Check the WebSocket URL, network access, and firewall, then retry.".to_owned()
        }
        WorkerConnectionStage::Negotiation => format!(
            "The WebSocket opened, but protocol negotiation failed ({}). Update the worker and UI to compatible versions.",
            error.code
        ),
        WorkerConnectionStage::Status => format!(
            "Protocol negotiation succeeded, but the worker status request failed ({}). Check that a compatible Loom worker is running.",
            error.code
        ),
        WorkerConnectionStage::CredentialRead
        | WorkerConnectionStage::InputValidation
        | WorkerConnectionStage::SshProvision
        | WorkerConnectionStage::LocalProvision => unreachable!(),
        WorkerConnectionStage::CredentialSave | WorkerConnectionStage::BootstrapSave => {
            unreachable!()
        }
    }
}

pub(crate) fn connection_placeholder(
    id: u64,
    url: String,
    connection_state: WorkerConnectionState,
    connection_detail: Option<String>,
) -> WorkerNodeEntry {
    WorkerNodeEntry {
        id,
        status: WorkerNodeStatus {
            node_id: url.clone(),
            name: safe_worker_url_label(&url),
            online: false,
            capabilities: CapabilitySet::default(),
            resources: WorkerNodeResources {
                cpu_count: 0,
                cpu_usage_percent: None,
                memory_usage_percent: None,
                memory_total_bytes: None,
                memory_available_bytes: None,
                disk_total_bytes: None,
                disk_available_bytes: None,
            },
        },
        is_local: false,
        remote_startup: false,
        url: Some(url),
        connection: None,
        connection_state,
        connection_detail,
        severe_load_streak: 0,
    }
}

pub(crate) fn transition_worker_connection_to_connecting(
    state: &mut WorkerConnectionState,
    has_connection: bool,
) -> Result<(), &'static str> {
    match (*state, has_connection) {
        (WorkerConnectionState::Connecting, _) => {
            Err("A connection attempt for this worker is already in progress.")
        }
        (WorkerConnectionState::Connected, true) => Err("This worker is already connected."),
        _ => {
            *state = WorkerConnectionState::Connecting;
            Ok(())
        }
    }
}

pub(crate) fn mark_worker_connection_failed(node: &mut WorkerNodeEntry, detail: String) -> bool {
    let cleanup_failed = node
        .connection
        .take()
        .is_some_and(|connection| connection.close().is_err());
    node.status.online = false;
    node.connection_state = WorkerConnectionState::Failed;
    node.connection_detail = Some(detail);
    cleanup_failed
}

pub(crate) fn safe_worker_url_label(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or_default();
    if let Some((scheme, remainder)) = without_query.split_once("://") {
        if let Some((authority, path)) = remainder.split_once('/') {
            let authority = authority.rsplit('@').next().unwrap_or(authority);
            return format!("{scheme}://{authority}/{path}");
        }
        let authority = remainder.rsplit('@').next().unwrap_or(remainder);
        return format!("{scheme}://{authority}");
    }
    without_query
        .rsplit('@')
        .next()
        .unwrap_or(without_query)
        .to_owned()
}

/// Validates a worker URL entered in the first-run setup or Settings -> Workers
/// form. The access token lives in its own masked field, so URLs carrying
/// whitespace or embedded credentials are rejected before any connection row is
/// created.
pub(crate) fn validate_worker_connect_url(url: &str, allow_ssh: bool) -> Result<(), String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("Enter the worker URL, for example ws://127.0.0.1:8765/ws.".to_owned());
    }
    if url.split_whitespace().count() > 1 {
        return Err(
            "Enter only the worker URL here. Enter the access token in its own field.".to_owned(),
        );
    }
    if worker_url_embeds_credential(url) {
        return Err(
            "Do not include credentials in the URL. Enter the access token in its own field."
                .to_owned(),
        );
    }
    if !allow_ssh && is_ssh_worker_url(url) {
        return Err(
            "SSH deployment is only available in the native client. Connect the browser to a \
             ws:// or wss:// worker instead."
                .to_owned(),
        );
    }
    let valid_scheme = url.starts_with("ws://")
        || url.starts_with("wss://")
        || (allow_ssh && is_ssh_worker_url(url));
    if !valid_scheme {
        return Err(if allow_ssh {
            "Invalid worker URL. Use a ws:// or wss:// WebSocket URL, or ssh://user@host."
        } else {
            "Invalid worker URL. Use a ws:// or wss:// WebSocket URL with the worker's WebSocket \
             path."
        }
        .to_owned());
    }
    Ok(())
}

pub(crate) fn worker_url_embeds_credential(url: &str) -> bool {
    let Some((_, remainder)) = url.split_once("://") else {
        return false;
    };
    let authority = remainder.split(['/', '?', '#']).next().unwrap_or_default();
    // The user in an `ssh://` URL is a login name, not a secret.
    if authority.contains('@') && !url.starts_with("ssh://") {
        return true;
    }
    let Some(query) = url.split_once('?').map(|(_, query)| query) else {
        return false;
    };
    query.split('&').any(|parameter| {
        let key = parameter.split('=').next().unwrap_or_default();
        matches!(
            key.to_ascii_lowercase().as_str(),
            "token"
                | "access_token"
                | "auth"
                | "authorization"
                | "bearer"
                | "key"
                | "api_key"
                | "password"
                | "secret"
                | "client_secret"
        )
    })
}

pub(crate) fn remove_worker_node_entry(
    nodes: &mut Vec<WorkerNodeEntry>,
    id: u64,
) -> Option<WorkerNodeEntry> {
    let index = nodes.iter().position(|node| node.id == id)?;
    if nodes[index].is_local() {
        return None;
    }
    Some(nodes.remove(index))
}

pub(crate) fn update_worker_node_status(
    nodes: &mut [WorkerNodeEntry],
    id: u64,
    mut status: WorkerNodeStatus,
) -> Option<String> {
    let node = nodes.iter_mut().find(|node| node.id == id)?;
    // An omitted list means the one this node already holds.
    if status.capabilities.is_empty() {
        status.capabilities = std::mem::take(&mut node.status.capabilities);
    }
    let recovered = !node.status.online && status.online;
    let message = recovered.then(|| format!("Worker node {} is online", status.name));
    node.status = status;
    message
}

/// The durable key a worker's remembered GitHub identity is stored under.
///
/// The startup connection is named by the endpoint it was reached at; every
/// other worker node is named by its address. A node with neither falls back to
/// its instance id, so it can never alias another worker.
pub(crate) fn worker_entry_identity_key(
    startup_endpoint: Option<&str>,
    node: &WorkerNodeEntry,
) -> String {
    if node.is_local {
        return crate::identity_store::worker_key(startup_endpoint);
    }
    node.url.as_deref().map_or_else(
        || node.status.node_id.clone(),
        |url| crate::identity_store::worker_key(Some(url)),
    )
}

pub(crate) fn initial_worker_nodes(
    local_status: WorkerNodeStatus,
    local_connection: ClientConnection,
    config: &WorkspaceConfig,
    local_url: Option<&str>,
) -> Vec<WorkerNodeEntry> {
    let nodes = vec![WorkerNodeEntry {
        id: ACTIVE_BACKEND_NODE_ENTRY_ID,
        status: local_status,
        is_local: true,
        remote_startup: local_url.is_some_and(endpoint_is_remote),
        url: None,
        connection: Some(local_connection),
        connection_state: WorkerConnectionState::Connected,
        connection_detail: None,
        severe_load_streak: 0,
    }];
    let _ = config;
    nodes
}
