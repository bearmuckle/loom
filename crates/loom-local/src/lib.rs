//! Native platform adapters: process arguments, workspace preparation, local
//! credential storage, the WebSocket client transport, and the workers a native
//! client installs.
//!
//! This crate deliberately has no normal dependency on any backend crate. A
//! native client runs its backend as a separate `loom-server` process: one the
//! [`local`] installer runs as a user service on this machine, one provisioned
//! over SSH, or one the user reaches by URL.

#[cfg(test)]
use std::{collections::BTreeMap, sync::Mutex};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use loom_core::{AgentSessionId, ErrorCode, LoomError, WorkspaceId};
use loom_model::{CredentialRef, GITHUB_COPILOT_DEFAULT_MODEL, ModelId};
use sha2::{Digest, Sha256};

pub mod client_update;
mod connection;
pub mod fleet_store;
pub mod local;
pub mod ssh;
mod transport;
pub mod worker;

pub use connection::{
    DEFAULT_REQUEST_TIMEOUT, RemoteConnection, RemoteConnectionOptions, RemoteSubscription,
};
/// Whether the native WebSocket transport can negotiate TLS (`wss://`).
///
/// Clients re-export this capability so they report what the transport can
/// really do instead of trusting a URL scheme.
pub use transport::{
    DEFAULT_MAX_FRAME_BYTES, MAX_FRAME_BYTES_ENV, WEBSOCKET_TLS_SUPPORTED,
    remote_url_is_secure_for_secrets, resolve_max_frame_bytes,
};
pub use transport::{WebSocketConnection, WebSocketTransport};

const PEER_CREDENTIAL_SERVICE: &str = "com.bearmuckle.loom.worker-peer";

type SecretResult<T> = std::result::Result<T, String>;

trait PeerCredentialBackend: Send + Sync {
    fn get(&self, reference: &str) -> SecretResult<Option<String>>;
    fn set(&self, reference: &str, token: &str) -> SecretResult<()>;
    fn delete(&self, reference: &str) -> SecretResult<()>;
}

struct OsCredentialBackend;

impl PeerCredentialBackend for OsCredentialBackend {
    fn get(&self, reference: &str) -> SecretResult<Option<String>> {
        let entry = keyring::Entry::new(PEER_CREDENTIAL_SERVICE, reference)
            .map_err(|error| error.to_string())?;
        match entry.get_password() {
            Ok(token) => Ok(Some(token)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    fn set(&self, reference: &str, token: &str) -> SecretResult<()> {
        let entry = keyring::Entry::new(PEER_CREDENTIAL_SERVICE, reference)
            .map_err(|error| error.to_string())?;
        entry.set_password(token).map_err(|error| error.to_string())
    }

    fn delete(&self, reference: &str) -> SecretResult<()> {
        let entry = keyring::Entry::new(PEER_CREDENTIAL_SERVICE, reference)
            .map_err(|error| error.to_string())?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }
}

pub struct PeerCredentialStore {
    backend: Arc<dyn PeerCredentialBackend>,
}

impl Default for PeerCredentialStore {
    fn default() -> Self {
        Self {
            backend: Arc::new(OsCredentialBackend),
        }
    }
}

impl PeerCredentialStore {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    fn with_backend(backend: Arc<dyn PeerCredentialBackend>) -> Self {
        Self { backend }
    }

    pub fn get(&self, workspace_id: WorkspaceId, url: &str) -> Result<Option<String>, LoomError> {
        self.backend
            .get(peer_credential_reference(workspace_id, url).as_str())
            .map_err(|error| peer_credential_error("read", error))
    }

    pub fn set(&self, workspace_id: WorkspaceId, url: &str, token: &str) -> Result<(), LoomError> {
        self.backend
            .set(peer_credential_reference(workspace_id, url).as_str(), token)
            .map_err(|error| peer_credential_error("save", error))
    }

    pub fn delete(&self, workspace_id: WorkspaceId, url: &str) -> Result<(), LoomError> {
        self.backend
            .delete(peer_credential_reference(workspace_id, url).as_str())
            .map_err(|error| peer_credential_error("remove", error))
    }
}

fn peer_credential_reference(workspace_id: WorkspaceId, url: &str) -> CredentialRef {
    let mut digest = Sha256::new();
    digest.update(workspace_id.to_string().as_bytes());
    digest.update([0]);
    digest.update(url.as_bytes());
    let key = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    CredentialRef::new(format!("worker-peer-{key}"))
}

fn peer_credential_error(operation: &str, error: String) -> LoomError {
    LoomError::new(
        ErrorCode::Internal,
        format!("could not {operation} worker-node credential in the OS credential store: {error}"),
        false,
    )
}

#[cfg(test)]
#[derive(Default)]
struct MemoryPeerCredentialBackend(Mutex<BTreeMap<String, String>>);

#[cfg(test)]
impl PeerCredentialBackend for MemoryPeerCredentialBackend {
    fn get(&self, reference: &str) -> SecretResult<Option<String>> {
        Ok(self.0.lock().unwrap().get(reference).cloned())
    }

    fn set(&self, reference: &str, token: &str) -> SecretResult<()> {
        self.0
            .lock()
            .unwrap()
            .insert(reference.to_owned(), token.to_owned());
        Ok(())
    }

    fn delete(&self, reference: &str) -> SecretResult<()> {
        self.0.lock().unwrap().remove(reference);
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct UiOptions {
    pub project: Option<PathBuf>,
    pub task: String,
    pub model: ModelId,
    pub remote: Option<String>,
    pub token: Option<String>,
    /// `--session <id>` or a `loom://session/<id>` argument: the session to
    /// open once the workspace has loaded.
    pub session: Option<AgentSessionId>,
    /// Delete the local worker's database when the setup installs it.
    pub reset_state: bool,
    /// `--server-binary` or `LOOM_SERVER_BINARY`: the `loom-server` executable
    /// the local install runs instead of downloading a release.
    pub server_binary: Option<PathBuf>,
    /// PEM file whose certificates are trusted in addition to the OS roots for
    /// `wss://` workers. `--ca` overrides the `LOOM_TLS_CA` environment
    /// variable.
    pub ca: Option<PathBuf>,
    /// Explicit opt-in that permits plaintext `ws://` to a non-loopback worker.
    pub allow_insecure_remote: bool,
}

/// The version reported by `--version`: the release version stamped at build
/// time, plus the revision when one was stamped.
pub fn build_version_label() -> String {
    version_label(
        option_env!("LOOM_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
        option_env!("LOOM_GIT_REVISION").unwrap_or("unknown"),
    )
}

/// Joins a version and revision the way the client's About pane does, omitting
/// an absent revision.
fn version_label(version: &str, revision: &str) -> String {
    let revision = revision.trim();
    if revision.is_empty() || revision == "unknown" {
        version.to_owned()
    } else {
        format!("{version} · {revision}")
    }
}

/// The usage text printed by `--help`.
fn usage_text() -> String {
    "Usage: loom-ui [--project PATH] [--task DESCRIPTION] [--model ID] [--remote URL] \
     [--session ID] [--ca PATH] [--allow-insecure-remote] [--server-binary PATH] \
     [--reset-state] [loom://session/ID]\n\
     \n\
     Options:\n\
     \x20 --project PATH        open this directory as the workspace\n\
     \x20 --task DESCRIPTION    initial task description\n\
     \x20 --model ID            model id to use\n\
     \x20 --remote URL          connect to this worker instead of the setup screen\n\
     \x20 --session ID          open this session once the workspace has loaded\n\
     \x20 --ca PATH             PEM file of additional trusted CAs for wss:// workers\n\
     \x20 --allow-insecure-remote\n\
     \x20                       allow plaintext ws:// to a non-loopback worker\n\
     \x20 --server-binary PATH  loom-server executable the local install runs\n\
     \x20 --reset-state         delete the local worker database during install\n\
     \x20 -h, --help            print this help and exit\n\
     \x20 -V, --version         print the version and exit\n\
     \n\
     LOOM_TLS_CA names the same PEM file as --ca when the flag is not given, and\n\
     LOOM_SERVER_BINARY names the same executable as --server-binary. Without\n\
     --remote the client connects to the worker it set up last time, or shows the\n\
     setup screen to install a worker on this machine or reach an existing one.\n\
     A loom://session/<id> argument is the same as --session <id>, and its\n\
     ?remote=<url> the same as --remote <url>. Links never carry a token; the\n\
     token comes from LOOM_TOKEN or the client's credential store."
        .to_owned()
}

/// Whether an argument is a `loom://` link rather than a flag or a value.
///
/// Any `loom://` argument is parsed as a link so a malformed one is refused
/// with the link's own error instead of "unknown argument".
fn looks_like_session_link(argument: &str) -> bool {
    argument
        .get(.."loom://".len())
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("loom://"))
}

/// Parses the id `--session` names.
fn parse_session_id(value: &str) -> Result<AgentSessionId, LoomError> {
    let value = value.trim();
    value.parse::<AgentSessionId>().map_err(|_| {
        LoomError::invalid_request(format!(
            "'{value}' is not a session id; take it from a session link or loom-cli"
        ))
    })
}

impl UiOptions {
    /// Parses the command line. `Ok(None)` means `--help` or `--version` already
    /// printed what was asked for and the process should exit successfully.
    pub fn parse<I>(args: I) -> Result<Option<Self>, LoomError>
    where
        I: IntoIterator<Item = String>,
    {
        let mut project = None;
        let mut task = "make a small repository change and validate it".to_owned();
        let mut model = env::var("LOOM_MODEL")
            .map(ModelId::new)
            .unwrap_or_else(|_| ModelId::new(GITHUB_COPILOT_DEFAULT_MODEL));
        let mut remote = env::var("LOOM_REMOTE_URL").ok();
        let token = env::var("LOOM_TOKEN").ok();
        let mut session = None;
        let mut reset_state = false;
        let mut ca = env::var_os("LOOM_TLS_CA").map(PathBuf::from);
        let mut allow_insecure_remote = false;
        let mut server_binary = env::var_os("LOOM_SERVER_BINARY")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let mut args = args.into_iter().skip(1);
        while let Some(argument) = args.next() {
            // A link handler hands the URL over as an argument, so it is
            // accepted wherever a flag is and fills the fields behind
            // `--session` and `--remote`.
            if looks_like_session_link(&argument) {
                let link = loom_core::SessionLink::parse(&argument)?;
                session = Some(link.session);
                if link.remote.is_some() {
                    remote = link.remote;
                }
                continue;
            }
            match argument.as_str() {
                "--project" => {
                    let value = args
                        .next()
                        .ok_or_else(|| LoomError::invalid_request("--project requires a path"))?;
                    project = Some(PathBuf::from(value));
                }
                "--task" => {
                    task = args.next().ok_or_else(|| {
                        LoomError::invalid_request("--task requires a description")
                    })?;
                    if task.trim().is_empty() {
                        return Err(LoomError::invalid_request(
                            "--task requires a non-empty description",
                        ));
                    }
                }
                "--model" => {
                    model = ModelId::new(args.next().ok_or_else(|| {
                        LoomError::invalid_request("--model requires a model id")
                    })?);
                    if model.as_str().trim().is_empty() {
                        return Err(LoomError::invalid_request(
                            "--model requires a non-empty model id",
                        ));
                    }
                }
                "--endpoint" => {
                    return Err(LoomError::invalid_request(
                        "--endpoint is no longer supported: the client runs its backend as a \
                         loom-server worker, so configure the OpenAI-compatible provider in \
                         Settings or with that worker's environment instead",
                    ));
                }
                "--demo" => {
                    return Err(LoomError::invalid_request(
                        "--demo is no longer supported: the client runs its backend as a \
                         loom-server worker, which has no deterministic demo mode",
                    ));
                }
                "--server-binary" => {
                    let value = args.next().ok_or_else(|| {
                        LoomError::invalid_request("--server-binary requires a path")
                    })?;
                    if value.trim().is_empty() {
                        return Err(LoomError::invalid_request(
                            "--server-binary requires a non-empty path",
                        ));
                    }
                    server_binary = Some(PathBuf::from(value));
                }
                "--remote" => {
                    let value = args
                        .next()
                        .ok_or_else(|| LoomError::invalid_request("--remote requires a URL"))?;
                    if value.trim().is_empty() {
                        return Err(LoomError::invalid_request(
                            "--remote requires a non-empty URL",
                        ));
                    }
                    remote = Some(value);
                }
                "--session" => {
                    let value = args.next().ok_or_else(|| {
                        LoomError::invalid_request("--session requires a session id")
                    })?;
                    session = Some(parse_session_id(&value)?);
                }
                "--ca" => {
                    let value = args.next().ok_or_else(|| {
                        LoomError::invalid_request("--ca requires a PEM file path")
                    })?;
                    if value.trim().is_empty() {
                        return Err(LoomError::invalid_request(
                            "--ca requires a non-empty PEM file path",
                        ));
                    }
                    ca = Some(PathBuf::from(value));
                }
                "--allow-insecure-remote" => {
                    allow_insecure_remote = true;
                }
                "--reset-state" => {
                    reset_state = true;
                }
                "--help" | "-h" => {
                    println!("{}", usage_text());
                    return Ok(None);
                }
                "--version" | "-V" => {
                    println!("loom-ui {}", build_version_label());
                    return Ok(None);
                }
                unknown => {
                    return Err(LoomError::invalid_request(format!(
                        "unknown argument '{unknown}'; use --help for usage"
                    )));
                }
            }
        }
        Ok(Some(Self {
            project,
            task,
            model,
            remote,
            token,
            session,
            reset_state,
            server_binary,
            ca,
            allow_insecure_remote,
        }))
    }
}

/// Resolves the default project root from a process working directory. Returns
/// an empty path when the working directory is inside Loom's own state
/// directory, because adopting an internal session root as a user project is
/// not useful. A non-empty result is canonicalized.
fn default_project_root(
    current_dir: io::Result<PathBuf>,
    state_directory: &Path,
) -> Result<PathBuf, LoomError> {
    let current = current_dir.map_err(|error| {
        LoomError::new(
            ErrorCode::WorkspaceAccessDenied,
            format!("could not determine current workspace: {error}"),
            false,
        )
    })?;
    let root = fs::canonicalize(current).map_err(|error| {
        LoomError::new(
            ErrorCode::WorkspaceAccessDenied,
            format!("could not open current workspace: {error}"),
            false,
        )
    })?;
    if root.starts_with(state_directory) {
        return Ok(PathBuf::new());
    }
    Ok(root)
}

/// Loom's own state directory, canonicalized when it already exists so it can
/// be compared against canonical working directories.
fn canonical_state_directory() -> PathBuf {
    let directory = loom_core::state_dir();
    if let Ok(canonical) = fs::canonicalize(&directory) {
        return canonical;
    }
    // The state directory does not exist yet, so canonicalize the state root
    // instead and name the `loom` subdirectory the shared helper appends.
    let root = loom_core::state_root();
    let root = fs::canonicalize(&root).unwrap_or(root);
    root.join("loom")
}

pub fn prepare_workspace(options: &UiOptions) -> Result<PathBuf, LoomError> {
    if let Some(project) = &options.project {
        let root = fs::canonicalize(project).map_err(|error| {
            LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!("could not open project '{}': {error}", project.display()),
                false,
            )
        })?;
        if !root.is_dir() {
            return Err(LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!("project '{}' is not a directory", root.display()),
                false,
            ));
        }
        return Ok(root);
    }
    default_project_root(env::current_dir(), &canonical_state_directory())
}

/// The state database the local worker keeps, shared across workspaces and
/// unchanged from when the client embedded its backend.
pub fn backend_persistence_path() -> PathBuf {
    loom_core::state_dir().join("state.db")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FailingCredentialBackend;

    impl PeerCredentialBackend for FailingCredentialBackend {
        fn get(&self, _: &str) -> SecretResult<Option<String>> {
            Err("read failed".to_owned())
        }

        fn set(&self, _: &str, _: &str) -> SecretResult<()> {
            Err("save failed".to_owned())
        }

        fn delete(&self, _: &str) -> SecretResult<()> {
            Err("remove failed".to_owned())
        }
    }

    #[test]
    fn ui_options_allow_explicit_workspace_and_task() {
        let options = UiOptions::parse([
            "loom-ui".to_owned(),
            "--project".to_owned(),
            "/tmp/project".to_owned(),
            "--task".to_owned(),
            "fix the agent flow".to_owned(),
            "--model".to_owned(),
            "gpt-4o-mini".to_owned(),
            "--server-binary".to_owned(),
            "/opt/loom/loom-server".to_owned(),
            "--remote".to_owned(),
            "ws://127.0.0.1:8080/ws".to_owned(),
            "--ca".to_owned(),
            "/tmp/loom-ca.pem".to_owned(),
            "--allow-insecure-remote".to_owned(),
            "--reset-state".to_owned(),
        ])
        .unwrap()
        .expect("arguments describe a runnable client");
        assert_eq!(options.project, Some(PathBuf::from("/tmp/project")));
        assert_eq!(options.task, "fix the agent flow");
        assert_eq!(options.model.as_str(), "gpt-4o-mini");
        assert_eq!(
            options.server_binary.as_deref(),
            Some(Path::new("/opt/loom/loom-server"))
        );
        assert_eq!(options.remote.as_deref(), Some("ws://127.0.0.1:8080/ws"));
        assert_eq!(options.ca.as_deref(), Some(Path::new("/tmp/loom-ca.pem")));
        assert!(options.allow_insecure_remote);
        assert!(options.reset_state);
        assert_eq!(options.session, None);
    }

    #[test]
    fn ui_options_open_the_session_a_flag_names() {
        let session = AgentSessionId::new();
        let options = UiOptions::parse([
            "loom-ui".to_owned(),
            "--remote".to_owned(),
            "ws://127.0.0.1:8080/ws".to_owned(),
            "--session".to_owned(),
            session.to_string(),
        ])
        .unwrap()
        .expect("a session and a worker describe a runnable client");
        assert_eq!(options.session, Some(session));
        assert_eq!(options.remote.as_deref(), Some("ws://127.0.0.1:8080/ws"));
    }

    #[test]
    fn ui_options_open_the_session_a_link_names() {
        let session = AgentSessionId::new();
        // The handler passes the whole URL as one argument, so `--remote` is
        // read from it exactly as if it had been given as a flag.
        let options = UiOptions::parse([
            "loom-ui".to_owned(),
            format!("loom://session/{session}?remote=ws%3A%2F%2F127.0.0.1%3A8791%2Fws"),
        ])
        .unwrap()
        .expect("a link describes a runnable client");
        assert_eq!(options.session, Some(session));
        assert_eq!(options.remote.as_deref(), Some("ws://127.0.0.1:8791/ws"));

        // A link without a worker keeps the worker the client was started for.
        let options = UiOptions::parse([
            "loom-ui".to_owned(),
            "--remote".to_owned(),
            "wss://loom.example/ws".to_owned(),
            format!("loom://session/{session}"),
        ])
        .unwrap()
        .expect("a link describes a runnable client");
        assert_eq!(options.session, Some(session));
        assert_eq!(options.remote.as_deref(), Some("wss://loom.example/ws"));
    }

    #[test]
    fn ui_options_refuse_a_session_a_link_cannot_carry() {
        let session = AgentSessionId::new();
        for arguments in [
            vec!["--session".to_owned()],
            vec!["--session".to_owned(), "not-a-session".to_owned()],
            vec!["--session".to_owned(), "  ".to_owned()],
            vec![format!("loom://session/{session}?token=secret")],
            vec!["loom://session/not-a-session".to_owned()],
            vec!["loom://project/".to_owned() + &session.to_string()],
        ] {
            let result = UiOptions::parse(
                std::iter::once("loom-ui".to_owned()).chain(arguments.iter().cloned()),
            );
            assert!(result.is_err(), "accepted arguments: {arguments:?}");
            assert_eq!(result.unwrap_err().code, ErrorCode::InvalidRequest);
        }
    }

    #[test]
    fn ui_options_reject_missing_empty_and_unknown_arguments() {
        for args in [
            vec!["--project"],
            vec!["--task"],
            vec!["--task", "   "],
            vec!["--model"],
            vec!["--model", "  "],
            vec!["--endpoint", "http://127.0.0.1:8000/v1"],
            vec!["--demo"],
            vec!["--server-binary"],
            vec!["--server-binary", "  "],
            vec!["--remote"],
            vec!["--remote", "  "],
            vec!["--ca"],
            vec!["--ca", "  "],
            vec!["--unknown"],
            vec!["-x"],
        ] {
            let result = UiOptions::parse(
                std::iter::once("loom-ui".to_owned())
                    .chain(args.iter().copied().map(str::to_owned)),
            );
            assert!(result.is_err(), "accepted arguments: {args:?}");
            assert_eq!(result.unwrap_err().code, ErrorCode::InvalidRequest);
        }
    }

    #[test]
    fn ui_options_defaults_and_environment_supply_the_tls_ca() {
        let defaults = UiOptions::parse(["loom-ui".to_owned()])
            .unwrap()
            .expect("no arguments describe a runnable client");
        assert_eq!(defaults.ca, None);
        assert!(!defaults.allow_insecure_remote);

        let options = UiOptions::parse([
            "loom-ui".to_owned(),
            "--ca".to_owned(),
            "/tmp/flag-ca.pem".to_owned(),
        ])
        .unwrap()
        .expect("a CA path describes a runnable client");
        assert_eq!(options.ca.as_deref(), Some(Path::new("/tmp/flag-ca.pem")));
    }

    #[test]
    fn ui_options_help_and_version_print_and_stop_argument_parsing() {
        for args in [
            vec!["--help"],
            vec!["-h", "--unknown"],
            vec!["--version"],
            vec!["-V", "--project"],
        ] {
            let result = UiOptions::parse(
                std::iter::once("loom-ui".to_owned())
                    .chain(args.iter().copied().map(str::to_owned)),
            );
            assert!(
                result.unwrap().is_none(),
                "expected printed output for {args:?}"
            );
        }
        assert!(!build_version_label().is_empty());
        assert!(usage_text().contains("--remote URL"));
        assert!(usage_text().contains("--session ID"));
        assert!(usage_text().contains("loom://session/<id>"));
        assert!(usage_text().contains("--ca PATH"));
        assert!(usage_text().contains("--allow-insecure-remote"));
        assert_eq!(version_label("v0.8.1", "a1b2c3d"), "v0.8.1 · a1b2c3d");
        assert_eq!(version_label("0.1.0", "unknown"), "0.1.0");
        assert_eq!(version_label("0.1.0", "   "), "0.1.0");
    }

    #[test]
    fn workspace_preparation_validates_and_initializes_a_repository() {
        let root = env::temp_dir().join(format!("loom-ui-platform-{}", WorkspaceId::new()));
        fs::create_dir_all(&root).unwrap();
        let mut options = UiOptions::parse(["loom-ui".to_owned()])
            .unwrap()
            .expect("no arguments describe a runnable client");
        options.project = Some(root.clone());
        let resolved = prepare_workspace(&options).unwrap();
        assert_eq!(resolved, fs::canonicalize(&root).unwrap());

        options.project = Some(root.join("missing"));
        assert_eq!(
            prepare_workspace(&options).unwrap_err().code,
            ErrorCode::WorkspaceAccessDenied
        );
        let file = root.join("not-a-directory");
        fs::write(&file, "file").unwrap();
        options.project = Some(file);
        assert_eq!(
            prepare_workspace(&options).unwrap_err().code,
            ErrorCode::WorkspaceAccessDenied
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn default_project_root_skips_loom_state_directories() {
        let base = env::temp_dir().join(format!("loom-ui-default-root-{}", WorkspaceId::new()));
        let state = base.join("state").join("loom");
        let internal = state
            .join("state.session-roots")
            .join("workspace")
            .join("session")
            .join("fs");
        let external = base.join("project");
        fs::create_dir_all(&internal).unwrap();
        fs::create_dir_all(&external).unwrap();
        let state = fs::canonicalize(&state).unwrap();
        let external = fs::canonicalize(&external).unwrap();

        assert_eq!(
            default_project_root(Ok(internal), &state).unwrap(),
            PathBuf::new()
        );
        assert_eq!(
            default_project_root(Ok(external.clone()), &state).unwrap(),
            external
        );
        assert_eq!(
            default_project_root(Ok(base.join("missing")), &state)
                .unwrap_err()
                .code,
            ErrorCode::WorkspaceAccessDenied
        );
        assert_eq!(
            default_project_root(
                Err(io::Error::new(io::ErrorKind::NotFound, "missing")),
                &state
            )
            .unwrap_err()
            .code,
            ErrorCode::WorkspaceAccessDenied
        );
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn canonical_state_directory_is_the_loom_state_directory() {
        assert_eq!(
            canonical_state_directory()
                .file_name()
                .and_then(|name| name.to_str()),
            Some("loom")
        );
    }

    #[test]
    fn workspace_preparation_defaults_to_the_process_directory_unless_it_is_internal() {
        let options = UiOptions::parse(["loom-ui".to_owned()])
            .unwrap()
            .expect("no arguments describe a runnable client");
        let root = prepare_workspace(&options).unwrap();
        let current = fs::canonicalize(env::current_dir().unwrap()).unwrap();
        if current.starts_with(canonical_state_directory()) {
            assert!(root.as_os_str().is_empty());
        } else {
            assert_eq!(root, current);
        }
    }

    #[test]
    fn persistence_is_shared_across_workspaces() {
        assert_eq!(
            backend_persistence_path(),
            loom_core::state_dir().join("state.db")
        );
    }

    #[test]
    fn remote_connection_rejects_unusable_ca_files_before_connecting() {
        let options = RemoteConnectionOptions {
            ca_certificate: Some(PathBuf::from("/nonexistent/loom-ca.pem")),
            allow_insecure_remote: false,
        };
        let error = RemoteConnection::connect("wss://worker.example/ws", "token", false, &options)
            .err()
            .expect("a missing CA file must be rejected");
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert!(
            error.message.contains("could not read the TLS CA file"),
            "{error}"
        );
    }

    #[test]
    fn remote_connection_defers_the_plaintext_guard_to_the_transport() {
        let options = RemoteConnectionOptions::default();
        let error =
            RemoteConnection::connect("ws://worker.example:8765/ws", "token", false, &options)
                .err()
                .expect("a plaintext remote endpoint must be refused");
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert!(error.message.contains("--allow-insecure-remote"), "{error}");
        const { assert!(super::WEBSOCKET_TLS_SUPPORTED) };
    }

    #[test]
    fn remote_connection_applies_the_configured_frame_limit() {
        use loom_protocol::{ClientRequest, ControlRequest, RequestEnvelope};

        // An unusable limit is rejected before anything is connected.
        let options = RemoteConnectionOptions::default();
        let error = RemoteConnection::connect_with_max_frame_bytes(
            "ws://127.0.0.1:1/ws",
            "token",
            false,
            &options,
            0,
        )
        .err()
        .expect("a zero frame limit must be rejected");
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert!(error.message.contains("greater than zero"), "{error}");

        // The option bounds the request this client sends and the response it
        // receives, with the reported failure naming the size and the limit.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let (url, token, server) = runtime.block_on(async {
            let backend = loom_server::InProcessBackend::new();
            let auth = Arc::new(loom_server::AuthTokenStore::new());
            let token = auth
                .insert("frame-limit-token", loom_server::AuthorizationScope::all())
                .unwrap();
            let server = loom_server::RemoteServer::new(
                backend,
                auth,
                loom_server::RemoteServerConfig::local_ephemeral(),
            )
            .bind()
            .await
            .unwrap();
            (server.websocket_url().to_owned(), token.token, server)
        });
        let request =
            || RequestEnvelope::new(ClientRequest::Control(ControlRequest::DiscoverCapabilities));

        let connection =
            RemoteConnection::connect_with_max_frame_bytes(&url, &token, false, &options, 64)
                .unwrap();
        let error = connection.request(request()).result.unwrap_err();
        assert_eq!(error.code, ErrorCode::PayloadTooLarge);
        assert!(error.message.starts_with("remote request of "), "{error}");
        assert!(error.message.contains("limit of 64 bytes"), "{error}");
        connection.close().unwrap();

        let connection =
            RemoteConnection::connect_with_max_frame_bytes(&url, &token, false, &options, 256)
                .unwrap();
        let error = connection.request(request()).result.unwrap_err();
        assert_eq!(error.code, ErrorCode::PayloadTooLarge);
        assert!(error.message.starts_with("remote response of "), "{error}");
        assert!(error.message.contains("limit of 256 bytes"), "{error}");
        connection.close().unwrap();

        runtime.block_on(server.stop()).unwrap();
    }

    #[test]
    fn peer_credentials_are_scoped_by_workspace_and_url_and_deleted_with_peer() {
        let backend = Arc::new(MemoryPeerCredentialBackend::default());
        let store = PeerCredentialStore::with_backend(backend);
        let workspace_id = WorkspaceId::new();
        let other_workspace_id = WorkspaceId::new();
        let first_url = "wss://worker.example/ws";
        let reference = peer_credential_reference(workspace_id, first_url);
        assert!(!reference.as_str().contains(first_url));

        store.set(workspace_id, first_url, "peer-secret").unwrap();

        assert_eq!(
            store.get(workspace_id, first_url).unwrap().as_deref(),
            Some("peer-secret")
        );
        assert_eq!(store.get(other_workspace_id, first_url).unwrap(), None);
        assert_eq!(
            store.get(workspace_id, "wss://other.example/ws").unwrap(),
            None
        );
        store.delete(workspace_id, first_url).unwrap();
        assert_eq!(store.get(workspace_id, first_url).unwrap(), None);
    }

    #[test]
    fn peer_credential_errors_are_wrapped_with_the_operation_name() {
        let store = PeerCredentialStore::with_backend(Arc::new(FailingCredentialBackend));
        let workspace_id = WorkspaceId::new();
        assert!(
            store
                .get(workspace_id, "wss://worker.example/ws")
                .unwrap_err()
                .message
                .contains("read worker-node credential")
        );
        assert!(
            store
                .set(workspace_id, "wss://worker.example/ws", "secret")
                .unwrap_err()
                .message
                .contains("save worker-node credential")
        );
        assert!(
            store
                .delete(workspace_id, "wss://worker.example/ws")
                .unwrap_err()
                .message
                .contains("remove worker-node credential")
        );
    }

    #[test]
    fn remote_connection_multiplexes_concurrent_requests_without_head_of_line_blocking() {
        use futures_util::{SinkExt, StreamExt};
        use loom_protocol::{
            ClientRequest, ControlRequest, RequestEnvelope, ResponseEnvelope, ServerResponse,
            WorkspaceResponse, decode_request, encode_response,
        };
        use tokio_tungstenite::tungstenite::{Message, http::header::SEC_WEBSOCKET_PROTOCOL};

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let (got_first_tx, got_first_rx) = std::sync::mpsc::sync_channel(1);
        let (release_first_tx, release_first_rx) = tokio::sync::oneshot::channel::<()>();
        let (url, server_task) = runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}", listener.local_addr().unwrap());
            let task = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut socket = tokio_tungstenite::accept_hdr_async(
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

                // Read first (slow) request, notify test so it submits the second,
                // answer the second immediately, and only answer the first once
                // the client confirms it already received the second response.
                let first = match socket.next().await.unwrap().unwrap() {
                    Message::Binary(bytes) => decode_request(&bytes).unwrap(),
                    other => panic!("expected binary first request, got {other:?}"),
                };
                let _ = got_first_tx.send(());
                let second = match socket.next().await.unwrap().unwrap() {
                    Message::Binary(bytes) => decode_request(&bytes).unwrap(),
                    other => panic!("expected binary second request, got {other:?}"),
                };
                let reply = |id| {
                    encode_response(&ResponseEnvelope::success(
                        id,
                        ServerResponse::Workspace(WorkspaceResponse::Workspaces {
                            workspaces: Vec::new(),
                        }),
                    ))
                    .unwrap()
                };
                socket
                    .send(Message::Binary(reply(second.request_id).into()))
                    .await
                    .unwrap();
                let _ = release_first_rx.await;
                socket
                    .send(Message::Binary(reply(first.request_id).into()))
                    .await
                    .unwrap();
            });
            (url, task)
        });

        let connection =
            RemoteConnection::connect(&url, "token", true, &RemoteConnectionOptions::default())
                .unwrap();

        let (order_tx, order_rx) = std::sync::mpsc::channel();
        let req1 =
            RequestEnvelope::new(ClientRequest::Control(ControlRequest::DiscoverCapabilities));
        let req2 =
            RequestEnvelope::new(ClientRequest::Control(ControlRequest::DiscoverCapabilities));
        let id1 = req1.request_id;
        let id2 = req2.request_id;

        let tx1 = order_tx.clone();
        connection.submit(req1, std::time::Duration::from_secs(5), move |response| {
            let _ = tx1.send((1, response.request_id, response.result.is_ok()));
        });
        got_first_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("server should receive first request");
        connection.submit(req2, std::time::Duration::from_secs(5), move |response| {
            let _ = order_tx.send((2, response.request_id, response.result.is_ok()));
        });

        let first_finished = order_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("second request must complete without waiting on first");
        assert_eq!(first_finished, (2, id2, true));
        let _ = release_first_tx.send(());
        let second_finished = order_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("first request must also complete");
        assert_eq!(second_finished, (1, id1, true));
        connection.close().unwrap();
        runtime.block_on(server_task).unwrap();
    }

    #[test]
    fn remote_connection_pushes_subscribed_events_and_cancels_on_drop() {
        use loom_core::{Capability, CapabilitySet};
        use loom_protocol::{
            ActivityDetail, CURRENT_PROTOCOL_VERSION, ClientRequest, ControlRequest, EventsRequest,
            EventsResponse, RequestEnvelope, ServerEvent, ServerResponse, SessionRequest,
            SessionResponse, WorkspaceRequest, WorkspaceResponse,
        };

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let (url, token, server) = runtime.block_on(async {
            let backend = loom_server::InProcessBackend::new();
            let auth = Arc::new(loom_server::AuthTokenStore::new());
            let token = auth
                .insert("push-token", loom_server::AuthorizationScope::all())
                .unwrap();
            let server = loom_server::RemoteServer::new(
                backend,
                auth,
                loom_server::RemoteServerConfig::local_ephemeral(),
            )
            .bind()
            .await
            .unwrap();
            (server.websocket_url().to_owned(), token.token, server)
        });

        let connection =
            RemoteConnection::connect(&url, &token, true, &RemoteConnectionOptions::default())
                .unwrap();

        connection
            .request(RequestEnvelope::new(ClientRequest::Control(
                ControlRequest::Negotiate {
                    client_version: CURRENT_PROTOCOL_VERSION,
                    capabilities: CapabilitySet::new([
                        Capability::ManageWorkspaces,
                        Capability::CreateAgentSession,
                        Capability::ReadAgentSession,
                        Capability::ControlAgentSession,
                        Capability::SubscribeSessionEvents,
                    ]),
                },
            )))
            .result
            .unwrap();

        let workspace_id = match connection
            .request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::CreateWorkspace {
                    name: "push-test".to_owned(),
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) => {
                workspace.id
            }
            other => panic!("unexpected workspace response: {other:?}"),
        };

        let session_id = match connection
            .request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::CreateAgentSessionInWorkspace {
                    workspace_id,
                    name: "initial".to_owned(),
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) => session.id,
            other => panic!("unexpected session response: {other:?}"),
        };

        let (pushed_tx, pushed_rx) = std::sync::mpsc::channel();
        let subscription = connection
            .subscribe(
                RequestEnvelope::new(ClientRequest::Events(EventsRequest::GetSessionEvents {
                    activity_detail: ActivityDetail::Full,
                    session_id: Some(session_id),
                    workspace_id: None,
                    after_sequence: None,
                    stream_epoch: None,
                })),
                move |response| pushed_tx.send(response).is_ok(),
            )
            .expect("subscription should start on live connection");

        // Trigger a session rename over the same multiplexed connection.
        connection
            .request(RequestEnvelope::new(ClientRequest::Session(
                SessionRequest::RenameAgentSession {
                    session_id,
                    name: "renamed-live".to_owned(),
                },
            )))
            .result
            .unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut saw_rename = false;
        while std::time::Instant::now() < deadline {
            let Ok(response) = pushed_rx.recv_timeout(std::time::Duration::from_millis(200)) else {
                continue;
            };
            let events = match response.result.unwrap() {
                ServerResponse::Events(EventsResponse::SessionEvents { events, .. }) => events,
                ServerResponse::Events(EventsResponse::SessionEventsSnapshot {
                    events, ..
                }) => events,
                other => panic!("unexpected pushed response: {other:?}"),
            };
            if events.iter().any(|envelope| {
                matches!(
                    &envelope.event,
                    ServerEvent::AgentSessionRenamed { name, .. } if name == "renamed-live"
                )
            }) {
                saw_rename = true;
                break;
            }
        }
        assert!(
            saw_rename,
            "expected live pushed AgentSessionRenamed event over native subscription"
        );

        // Dropping the subscription cancels it cleanly while keeping the socket usable.
        drop(subscription);
        connection
            .request(RequestEnvelope::new(ClientRequest::Control(
                ControlRequest::DiscoverCapabilities,
            )))
            .result
            .unwrap();

        connection.close().unwrap();
        runtime.block_on(server.stop()).unwrap();
    }
}
