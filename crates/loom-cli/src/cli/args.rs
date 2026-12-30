//! Argument parsing for `loom-cli`.
//!
//! Parsing is a two-phase split so that global flags are genuinely accepted
//! anywhere: the first pass turns the tokens into flags and positional words,
//! knowing only each flag's arity, and the second pass interprets the flags for
//! the verb the first positional word names. Both `--flag value` and
//! `--flag=value` forms reach the same place, and a flag the verb does not use
//! is a usage error rather than something silently ignored.

use std::{
    path::{Component, Path, PathBuf},
    str::FromStr,
};

use loom_core::{AgentSessionId, RequestId, RunId, TaskId, ToolCallId, WorkspaceId};
use loom_model::ModelId;

/// The budget `--max-bytes` defaults to.
pub(crate) const DEFAULT_MAX_BYTES: usize = 4096;
/// The smallest budget `--max-bytes` accepts.
pub(crate) const MIN_MAX_BYTES: usize = 64;
/// How many events `peek` asks for by default.
pub(crate) const DEFAULT_LINES: u32 = 200;
/// The model `run` falls back to when the worker offers no credentialed
/// provider to derive one from.
pub(crate) const DEFAULT_MODEL: &str = "deterministic/demo";
/// The worker URL a command connects to when neither `--connect` nor `LOOM_URL`
/// names one.
pub(crate) const DEFAULT_CONNECT_URL: &str = "ws://127.0.0.1:8765/ws";
/// How many of the task's leading words a derived session name keeps.
const NAME_WORDS: usize = 6;
/// The longest derived session name, in characters.
const NAME_MAX_CHARS: usize = 48;
/// The name `run` uses when the task has no words at all.
const NAME_FALLBACK: &str = "loom-cli run";
/// How long `wait` polls before it reports `deadline_exceeded`.
pub(crate) const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 60;
/// How many project messages `project messages` asks for by default.
pub(crate) const DEFAULT_MESSAGE_LIMIT: u32 = 100;
/// The largest page `project messages --limit` accepts.
pub(crate) const MAX_MESSAGE_LIMIT: u32 = 512;
/// The confidence `jev triage --apply` requires by default before it approves.
pub(crate) const DEFAULT_JEV_THRESHOLD: f64 = 0.9;
/// The largest state `jev ask` sends, which is the endpoint's documented ceiling.
pub(crate) const MAX_JEV_STATE_BYTES: usize = 128 * 1024;
/// The most choice labels one Jev question may offer.
pub(crate) const MAX_JEV_OPTIONS: usize = 255;
/// The error reported when a device-login verb targets a plaintext non-loopback
/// worker URL. `--allow-insecure-remote` never overrides this rule.
pub(crate) const INSECURE_COPILOT_LOGIN_MESSAGE: &str = "GitHub Copilot sign-in requires a secure \
     worker connection (wss:// or loopback ws://); --allow-insecure-remote does not override this \
     check";

/// How much detail a verb asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Format {
    Text,
    Jsonl,
}

/// A session id as the caller spelled it: a full id, or a short prefix of one
/// that is resolved against the worker's sessions before the verb runs.
///
/// A full id is kept as it is and costs no listing request. A prefix is one to
/// 32 hex digits of an id with the hyphens optional, so anything that is
/// neither a full id nor a plausible prefix is still the usage error it was.
#[derive(Clone, Debug)]
pub(crate) struct SessionRef {
    raw: String,
    /// The full id: `Some` when a full id was typed, and filled in by the
    /// resolution pass for a prefix.
    full: Option<AgentSessionId>,
}

impl SessionRef {
    /// Reads one session id argument: a full id, or a prefix of one.
    fn parse(what: &str, value: &str) -> Result<Self, String> {
        match value.parse::<AgentSessionId>() {
            Ok(id) => Ok(Self {
                raw: value.to_owned(),
                full: Some(id),
            }),
            Err(_) if is_session_prefix(value) => Ok(Self {
                raw: value.to_owned(),
                full: None,
            }),
            Err(_) => Err(format!("'{value}' is not a valid {what}")),
        }
    }

    /// The argument as the caller spelled it, which an error reports.
    pub(crate) fn raw(&self) -> &str {
        &self.raw
    }

    /// The full id, or `None` while a prefix still needs resolving.
    pub(crate) fn full(&self) -> Option<AgentSessionId> {
        self.full
    }

    /// Whether this input is a prefix the resolution pass has to resolve.
    pub(crate) fn is_prefix(&self) -> bool {
        self.full.is_none()
    }

    /// Records the one id the prefix named.
    pub(crate) fn resolve(&mut self, id: AgentSessionId) {
        self.full = Some(id);
    }

    /// The hex digits of the argument, lowercased: the form a prefix is
    /// compared in, because an id is printed with hyphens and may be typed
    /// without them and in either case.
    pub(crate) fn hex(&self) -> String {
        session_hex(&self.raw)
    }
}

/// The test-facing shapes of a session input: the argument as it was typed,
/// and equality with the full id it resolved to.
#[cfg(test)]
impl std::fmt::Display for SessionRef {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.raw)
    }
}

#[cfg(test)]
impl PartialEq<AgentSessionId> for SessionRef {
    fn eq(&self, other: &AgentSessionId) -> bool {
        self.full == Some(*other)
    }
}

/// The hex digits of `value`, lowercased and without hyphens.
pub(crate) fn session_hex(value: &str) -> String {
    value
        .chars()
        .filter(|character| *character != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether `value` is a prefix of a hyphenated id: one to 32 hex digits, with
/// hyphens allowed anywhere between them.
fn is_session_prefix(value: &str) -> bool {
    let mut digits = 0;
    for character in value.chars() {
        if character == '-' {
            continue;
        }
        if !character.is_ascii_hexdigit() {
            return false;
        }
        digits += 1;
    }
    (1..=32).contains(&digits)
}

/// The flags of `project migrate`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MigrateArgs {
    /// The target worker's URL; absent only for a dry run.
    pub to: Option<String>,
    pub to_token_file: Option<PathBuf>,
    pub to_workspace: Option<WorkspaceId>,
    pub dry_run: bool,
    pub acknowledge_local_state: bool,
    pub keep_source: bool,
}

/// Settings every verb shares.
#[derive(Clone, Debug, Default)]
pub(crate) struct Globals {
    pub connect: Option<String>,
    pub token_file: Option<PathBuf>,
    pub ca_file: Option<PathBuf>,
    pub allow_insecure_remote: bool,
    pub max_frame_bytes: Option<usize>,
    pub json: bool,
}

/// The flags of `events`.
#[derive(Clone, Debug)]
pub(crate) struct EventsArgs {
    pub session: SessionRef,
    pub after: Option<u64>,
    pub cursor_file: Option<PathBuf>,
    pub follow: bool,
    /// `--timeout`: the bound of a `--follow`, in seconds. `None` follows until
    /// the run completes, the journal stalls the caller, or the process is
    /// interrupted.
    pub timeout_secs: Option<u64>,
    pub format: Format,
    pub max_bytes: usize,
}

/// The flags of `peek`.
#[derive(Clone, Debug)]
pub(crate) struct PeekArgs {
    pub session: SessionRef,
    pub lines: u32,
    pub format: Format,
    pub max_bytes: usize,
}

/// The preset `--approval-policy` selects.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ApprovalPreset {
    /// The shipped policy: reads and destructive actions run, writes, commands,
    /// and network access ask first.
    Default,
    /// Every action kind runs without a prompt.
    Auto,
}

/// One input `run` attaches to a session it creates: a repository to clone or a
/// local directory to mount, and the relative path it lands at.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Attach {
    pub source: String,
    pub path: String,
    /// The revision to clone for a repository; always absent for a directory.
    pub revision: Option<String>,
}

/// What `wait` waits for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WaitUntil {
    /// A pending approval or question, which is exit `3` at once.
    Blocked,
    /// A completed, failed, or cancelled run.
    Terminal,
}

/// How `status` renders its answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StatusFormat {
    Text,
    /// One declaration line: `working: …`, `blocked: …`, and so on.
    Verb,
}

/// The flags of `run`.
#[derive(Clone, Debug)]
pub(crate) struct RunArgs {
    pub workspace: WorkspaceId,
    /// The task text, either `--task` or the contents of `--task-file`.
    pub task: String,
    /// The session to reuse or create, derived from the task when absent.
    pub name: String,
    /// `--model`, or `None` when the flag was absent and the model is derived
    /// from the worker's providers at run time.
    pub model: Option<ModelId>,
    /// `--repo`, attached only when this invocation creates the session.
    pub repository: Option<Attach>,
    /// `--as-directory`, attached only when this invocation creates the session.
    pub directory: Option<Attach>,
    /// `--approval-policy`, or `None` when the flag was absent. A created
    /// session gets the default preset when it is absent; a reused session is
    /// only changed when the flag was given.
    pub approval: Option<ApprovalPreset>,
    /// The run start's idempotency key, or `None` when the caller left it open.
    pub request_id: Option<RequestId>,
    /// `--new`: create a session unconditionally instead of reusing one by
    /// name.
    pub new: bool,
    /// `--project`: the project root the session is a sub project of. The
    /// session is reused only among that project's sub projects and created
    /// with `Project/CreateSubProject`, so a client lists it beneath the
    /// project instead of as a project of its own.
    pub project: Option<SessionRef>,
    /// `--child-model` and `--child-model-for`: the child model entries stored
    /// on the session's project before the run starts.
    pub child_models: ChildModelChanges,
}

/// The child model entries one command changes. Entries a flag does not name
/// keep their stored value, so a command never drops a kind it did not mention.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ChildModelChanges {
    /// `--clear`: start from an empty policy.
    pub clear: bool,
    /// `--child-model` (`Some(Some(id))`) or `--no-child-model` (`Some(None)`).
    pub default_model: Option<Option<String>>,
    /// `--child-model-for <kind>=<id>`, with normalized kinds.
    pub set_kinds: Vec<(String, String)>,
    /// `--unset-kind <kind>`, normalized.
    pub unset_kinds: Vec<String>,
}

impl ChildModelChanges {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The policy these changes turn `stored` into.
    pub(crate) fn apply(
        &self,
        stored: loom_core::ProjectChildModelPolicy,
    ) -> loom_core::ProjectChildModelPolicy {
        let mut policy = if self.clear {
            loom_core::ProjectChildModelPolicy::default()
        } else {
            stored
        };
        if let Some(default_model) = &self.default_model {
            policy.default_model_id = default_model.clone();
        }
        for kind in &self.unset_kinds {
            policy.by_kind.remove(kind);
        }
        for (kind, model) in &self.set_kinds {
            policy.by_kind.insert(kind.clone(), model.clone());
        }
        policy
    }
}

/// Where `providers set-key` reads the API key. The secret itself is not stored
/// here: the verb reads it when it runs, so a debug print of the parsed command
/// cannot contain the key.
#[derive(Clone, Debug)]
pub(crate) enum ProviderKeySource {
    Env(String),
    File(PathBuf),
}

/// The flags of `providers set-key`.
#[derive(Clone, Debug)]
pub(crate) struct ProviderSetKeyArgs {
    pub provider: String,
    pub source: ProviderKeySource,
}

/// The flags of `providers login`.
///
/// The client never performs the OAuth exchange or touches a token: it asks the
/// worker to start the device flow, prints only the public verification URL and
/// user code, and optionally polls until the worker finishes storing the
/// credential.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProviderLoginArgs {
    pub provider: String,
    pub no_wait: bool,
    pub timeout_secs: Option<u64>,
}

/// The flags of `providers add`.
///
/// The provider is an OpenAI-compatible gateway the operator supplies: its id,
/// its chat-completions endpoint, and the models it serves. The models keep the
/// order given, and `--default-model` names the one stored first, which is the
/// model `run` starts when it derives a model from the worker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProviderAddArgs {
    pub provider: String,
    pub endpoint: String,
    pub models: Vec<String>,
    pub default_model: Option<String>,
}

impl ProviderAddArgs {
    /// The models in the order the worker stores them: the default model
    /// first, then the rest as they were given.
    pub(crate) fn ordered_models(&self) -> Vec<String> {
        let Some(default) = &self.default_model else {
            return self.models.clone();
        };
        let mut models = Vec::with_capacity(self.models.len());
        models.push(default.clone());
        models.extend(
            self.models
                .iter()
                .filter(|model| *model != default)
                .cloned(),
        );
        models
    }
}

/// The flags of `retention set`.
///
/// Each field is `None` when its flag was absent, so that value is kept from
/// the policy the worker already stores. A window flag carries `Some(None)` for
/// `off`, which disables that window.
#[derive(Clone, Debug, Default)]
pub(crate) struct RetentionSetArgs {
    pub window_ms: Option<Option<u64>>,
    pub force_discard_worktrees: Option<bool>,
    pub sub_agent_ms: Option<Option<u64>>,
}

/// The flags of `cache prune`.
///
/// `yes` is what turns the listing into a removal. `root` names the build-cache
/// directory instead of the one derived from the connected URL, which is what a
/// worker behind `--instance-name` or an explicit `--persistence`, or one on
/// another host, needs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CachePruneArgs {
    pub yes: bool,
    pub root: Option<PathBuf>,
}

/// Where the `jev` verbs find their key and which endpoint and model they call.
///
/// The secret is never stored here: the verb reads the file when it runs, so a
/// debug print of a parsed command cannot contain a key. `None` fields were not
/// named on the command line and are resolved by the verb, which is what lets
/// `jev status` report the path it would read without any flag at all.
#[derive(Clone, Debug, Default)]
pub(crate) struct JevFlags {
    pub source: Option<String>,
    pub key_file: Option<PathBuf>,
    pub endpoint: Option<String>,
    pub model: Option<String>,
}

/// The flags of `jev ask`: one choice question over a bounded state.
#[derive(Clone, Debug)]
pub(crate) struct JevAskArgs {
    pub state: String,
    pub question: String,
    /// The choice labels, each with the condition under which it applies.
    pub options: Vec<(String, String)>,
    pub flags: JevFlags,
}

/// The flags of `jev triage`: the approval one session waits on.
#[derive(Clone, Debug)]
pub(crate) struct JevTriageArgs {
    pub session: AgentSessionId,
    pub flags: JevFlags,
    /// `--apply`: approve the call when the verdict clears every guard.
    pub apply: bool,
    pub threshold: f64,
    /// The approval's idempotency key, or `None` when the caller left it open.
    pub request_id: Option<RequestId>,
}

/// The action a `project child` sub-verb sends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProjectChildAction {
    Pause,
    Resume,
    Interrupt,
    Cancel,
}

impl ProjectChildAction {
    /// The word the sub-verb is spelled with, which is also printed and
    /// reported in the `--json` payload.
    pub(crate) const fn word(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Interrupt => "interrupt",
            Self::Cancel => "cancel",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Verb {
    Doctor,
    Node,
    WhoAmI,
    Ls {
        workspace: Option<WorkspaceId>,
        archived: bool,
    },
    Get {
        session: SessionRef,
        metadata: bool,
    },
    Events(EventsArgs),
    Peek(PeekArgs),
    /// Boxed because the box keeps every variant small: a `Verb` is carried by
    /// one `Invocation` for the life of a command line.
    Run(Box<RunArgs>),
    Send {
        run: RunId,
        text: String,
        /// The collaboration mutation's idempotency key, or `None` when the
        /// caller left it open.
        request_id: Option<RequestId>,
    },
    Answer {
        run: RunId,
        text: String,
        /// The collaboration mutation's idempotency key, or `None` when the
        /// caller left it open.
        request_id: Option<RequestId>,
    },
    Approve {
        run: RunId,
        tool_call: ToolCallId,
        /// The control mutation's idempotency key, or `None` when the caller
        /// left it open.
        request_id: Option<RequestId>,
    },
    Deny {
        run: RunId,
        tool_call: ToolCallId,
        reason: Option<String>,
        /// The control mutation's idempotency key, or `None` when the caller
        /// left it open.
        request_id: Option<RequestId>,
    },
    Stop {
        run: RunId,
        archive: Option<SessionRef>,
        retry_on_conflict: bool,
        /// The interrupt's idempotency key, or `None` when the caller left it
        /// open. An archive is keyed by an id derived from it.
        request_id: Option<RequestId>,
    },
    Wait {
        session: SessionRef,
        until: WaitUntil,
        timeout_secs: u64,
    },
    Status {
        session: SessionRef,
        format: StatusFormat,
        /// `--tree`: also print the project the session belongs to.
        tree: bool,
    },
    Liveness {
        session: SessionRef,
    },
    Result {
        session: SessionRef,
        task: Option<TaskId>,
    },
    RetentionGet,
    RetentionSet(RetentionSetArgs),
    /// `cache prune`: list the per-session build caches, and remove the ones of
    /// archived or vanished sessions under `--yes`.
    CachePrune(CachePruneArgs),
    ProvidersList,
    ProvidersSetKey(ProviderSetKeyArgs),
    /// `providers add`: register an OpenAI-compatible provider.
    ProvidersAdd(ProviderAddArgs),
    /// `providers remove`: drop an OpenAI-compatible provider and its key.
    ProvidersRemove {
        provider: String,
    },
    /// `providers discover`: replace one provider's models with the endpoint's
    /// own `/models` catalog.
    ProvidersDiscover {
        provider: String,
    },
    /// `providers login`: start the GitHub Copilot device-login flow on the
    /// worker and optionally poll until it completes.
    ProvidersLogin(ProviderLoginArgs),
    /// `providers login-status`: poll one in-flight GitHub Copilot device login.
    ProvidersLoginStatus {
        login_id: String,
    },
    /// `jev status`: the key, endpoint, and model a Jev call would use.
    /// Renders a captured wire frame as JSON.
    WireDump {
        path: PathBuf,
    },
    JevStatus(JevFlags),
    /// `jev ask`: one raw choice question to the decision model.
    JevAsk(Box<JevAskArgs>),
    /// `jev triage`: a suggested verdict for the approval a session waits on.
    JevTriage(Box<JevTriageArgs>),
    /// `models list`: the models of the configured providers, optionally of one
    /// exact provider.
    ModelsList {
        provider: Option<String>,
    },
    /// `session archive`: archive one session, and its descendants when the id
    /// is a project root that cascades. `yes` acknowledges that cascade.
    SessionArchive {
        session: SessionRef,
        yes: bool,
        /// The archive request's idempotency key, or `None` when the caller
        /// left it open. The project pre-read is never keyed.
        request_id: Option<RequestId>,
    },
    /// `session delete`: the explicit spelling of `delete`.
    SessionDelete {
        session: SessionRef,
        force: bool,
        yes: bool,
        /// The deletion's idempotency key, or `None` when the caller left it
        /// open. The project pre-read is never keyed.
        request_id: Option<RequestId>,
    },
    /// `project archive`: archive a project root with its idle members.
    ProjectArchive {
        session: SessionRef,
        /// The archive request's idempotency key, or `None` when the caller
        /// left it open. The project pre-read is never keyed.
        request_id: Option<RequestId>,
    },
    /// `project delete`: delete a project root with its tree.
    ProjectDelete {
        session: SessionRef,
        force: bool,
        yes: bool,
        /// The deletion's idempotency key, or `None` when the caller left it
        /// open. The project pre-read is never keyed.
        request_id: Option<RequestId>,
    },
    /// `project migrate`: move a project's stored state to another worker.
    ProjectMigrate {
        session: SessionRef,
        args: MigrateArgs,
    },
    /// `project worktrees`: every checkout the project's snapshot records.
    ProjectWorktrees {
        session: SessionRef,
    },
    /// `project worktree get`: one delegated task's durable worktree record.
    ProjectWorktreeGet {
        session: SessionRef,
        task: TaskId,
    },
    /// `project worktree diff`: the worker's bounded review of one checkout.
    ProjectWorktreeDiff {
        session: SessionRef,
        task: TaskId,
    },
    /// `project worktree integrate`: fast-forward the parent with the task's
    /// result, expecting `expected_parent_revision` (or the record's base
    /// revision) as the parent tip.
    ProjectWorktreeIntegrate {
        session: SessionRef,
        task: TaskId,
        expected_parent_revision: Option<String>,
        /// The integration request's idempotency key, or `None` when the
        /// caller left it open. The project pre-read is never keyed.
        request_id: Option<RequestId>,
    },
    /// `project worktree cleanup`: keep or remove one delegated task's
    /// checkout.
    ProjectWorktreeCleanup {
        session: SessionRef,
        task: TaskId,
        disposition: WorktreeDisposition,
        /// The cleanup request's idempotency key, or `None` when the caller
        /// left it open. The project pre-read is never keyed.
        request_id: Option<RequestId>,
    },
    /// `delete`: the id is the confirmation. `force` discards dirty or locked
    /// worktrees; `yes` acknowledges a cascade or a force discard.
    Delete {
        session: SessionRef,
        force: bool,
        yes: bool,
        /// The deletion's idempotency key, or `None` when the caller left it
        /// open.
        request_id: Option<RequestId>,
    },
    /// `project models get`: the project's child model policy.
    ProjectModelsGet {
        session: SessionRef,
    },
    /// `project models set`: change the project's child model policy.
    ProjectModelsSet {
        session: SessionRef,
        changes: ChildModelChanges,
        /// The change's idempotency key, or `None` when the caller left it
        /// open.
        request_id: Option<RequestId>,
    },
    /// `project get`: the hierarchy and parent project of one member.
    ProjectGet {
        session: SessionRef,
    },
    /// `project tree`: the same hierarchy as an indented pre-order tree.
    ProjectTree {
        session: SessionRef,
    },
    /// `project tasks`: the project's delegated tasks.
    ProjectTasks {
        session: SessionRef,
    },
    /// `project children`: the direct children of the addressed session.
    ProjectChildren {
        session: SessionRef,
    },
    /// `project messages`: one page of the project's agent message history.
    ProjectMessages {
        session: SessionRef,
        after: Option<u64>,
        limit: u32,
    },
    /// `project send`: a direction to a delegated child's active run.
    ProjectSend {
        session: SessionRef,
        text: String,
        /// The direction's idempotency key, or `None` when the caller left it
        /// open. The pre-reads before it are never keyed.
        request_id: Option<RequestId>,
    },
    /// `project child`: one control action on a delegated task.
    ProjectChild {
        session: SessionRef,
        task: TaskId,
        action: ProjectChildAction,
        /// The control request's idempotency key, or `None` when the caller
        /// left it open. The project pre-read is never keyed.
        request_id: Option<RequestId>,
    },
    FleetList,
    FleetEnrollWorker {
        label: Option<String>,
        ttl_secs: u32,
    },
    FleetRetireWorker {
        worker_id: loom_core::WorkerId,
    },
    FleetDevices,
    FleetPairDevice {
        ttl_secs: u32,
    },
    FleetRevokeDevice {
        device_id: loom_core::DeviceId,
    },
    FleetRotateKeys,
    Pair {
        link: String,
        device_name: Option<String>,
    },
}

impl Verb {
    /// Visits every session id input of the verb, in the order the command line
    /// spells them.
    ///
    /// The match is exhaustive on purpose: a variant that adds a session input
    /// has to be added here too, which is what keeps the resolution pass and
    /// the dispatch below in step.
    pub(crate) fn for_each_session_mut(&mut self, visit: &mut impl FnMut(&mut SessionRef)) {
        match self {
            // Verbs whose inputs are workspace, run, task, tool call, or
            // provider ids, and the ones that take no id at all.
            Verb::Doctor
            | Verb::Node
            | Verb::WhoAmI
            | Verb::Ls { .. }
            | Verb::RetentionGet
            | Verb::RetentionSet(_)
            | Verb::CachePrune(_)
            | Verb::ProvidersList
            | Verb::ProvidersSetKey(_)
            | Verb::ProvidersAdd(_)
            | Verb::ProvidersRemove { .. }
            | Verb::ProvidersDiscover { .. }
            | Verb::ProvidersLogin(_)
            | Verb::ProvidersLoginStatus { .. }
            | Verb::WireDump { .. }
            | Verb::JevStatus(_)
            | Verb::JevAsk(_)
            | Verb::JevTriage(_)
            | Verb::ModelsList { .. }
            | Verb::Send { .. }
            | Verb::Answer { .. }
            | Verb::Approve { .. }
            | Verb::Deny { .. }
            | Verb::FleetList
            | Verb::FleetEnrollWorker { .. }
            | Verb::FleetRetireWorker { .. }
            | Verb::FleetDevices
            | Verb::FleetPairDevice { .. }
            | Verb::FleetRevokeDevice { .. }
            | Verb::FleetRotateKeys
            | Verb::Pair { .. } => {}
            Verb::Get { session, .. } => visit(session),
            Verb::Events(args) => visit(&mut args.session),
            Verb::Peek(args) => visit(&mut args.session),
            // `run` names a session only through `--project`.
            Verb::Run(args) => {
                if let Some(project) = &mut args.project {
                    visit(project);
                }
            }
            // `stop` names one only through `--session` with `--archive`.
            Verb::Stop { archive, .. } => {
                if let Some(archive) = archive {
                    visit(archive);
                }
            }
            Verb::Wait { session, .. }
            | Verb::Status { session, .. }
            | Verb::Liveness { session }
            | Verb::Result { session, .. }
            | Verb::SessionArchive { session, .. }
            | Verb::SessionDelete { session, .. }
            | Verb::ProjectArchive { session, .. }
            | Verb::ProjectDelete { session, .. }
            | Verb::ProjectMigrate { session, .. }
            | Verb::ProjectWorktrees { session }
            | Verb::ProjectWorktreeGet { session, .. }
            | Verb::ProjectWorktreeDiff { session, .. }
            | Verb::ProjectWorktreeIntegrate { session, .. }
            | Verb::ProjectWorktreeCleanup { session, .. }
            | Verb::Delete { session, .. }
            | Verb::ProjectModelsGet { session }
            | Verb::ProjectModelsSet { session, .. }
            | Verb::ProjectGet { session }
            | Verb::ProjectTree { session }
            | Verb::ProjectTasks { session }
            | Verb::ProjectChildren { session }
            | Verb::ProjectMessages { session, .. }
            | Verb::ProjectSend { session, .. }
            | Verb::ProjectChild { session, .. } => visit(session),
        }
    }

    /// Whether any session input is a short prefix the resolution pass has to
    /// resolve before the verb runs.
    #[cfg(test)]
    pub(crate) fn needs_session_resolution(&self) -> bool {
        let mut prefix = false;
        let mut verb = self.clone();
        verb.for_each_session_mut(&mut |session| {
            prefix |= session.is_prefix();
        });
        prefix
    }
}

/// The disposition `project worktree cleanup` asks the worker for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WorktreeDisposition {
    /// Keep the checkout and record it as retained.
    Keep,
    /// Remove the checkout, which the worker refuses while it holds changes.
    Remove,
    /// Remove the checkout together with the uncommitted changes it holds.
    Discard,
}

impl WorktreeDisposition {
    /// The flag spelling, which text and `--json` output report.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Remove => "remove",
            Self::Discard => "discard",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Invocation {
    pub globals: Globals,
    pub verb: Verb,
}

pub(crate) enum Parsed {
    /// Print this text: the global manual, or one verb's page when the command
    /// line named a verb.
    Help(&'static str),
    /// Boxed because the box keeps the enum small: parsing succeeds once per
    /// command line, so one allocation costs nothing a caller can observe.
    Run(Box<Invocation>),
}

/// The verb's name, as printed and as reported in a `--json` envelope.
pub(crate) fn verb_name(verb: &Verb) -> &'static str {
    match verb {
        Verb::Doctor => "doctor",
        Verb::Node => "node",
        Verb::WhoAmI => "whoami",
        Verb::Ls { .. } => "ls",
        Verb::Get { .. } => "get",
        Verb::Events(_) => "events",
        Verb::Peek(_) => "peek",
        Verb::Run(_) => "run",
        Verb::Send { .. } => "send",
        Verb::Answer { .. } => "answer",
        Verb::Approve { .. } => "approve",
        Verb::Deny { .. } => "deny",
        Verb::Stop { .. } => "stop",
        Verb::Wait { .. } => "wait",
        Verb::Status { .. } => "status",
        Verb::Liveness { .. } => "liveness",
        Verb::Result { .. } => "result",
        Verb::RetentionGet => "retention get",
        Verb::RetentionSet(_) => "retention set",
        Verb::CachePrune(_) => "cache prune",
        Verb::ProvidersList => "providers list",
        Verb::ProvidersSetKey(_) => "providers set-key",
        Verb::ProvidersAdd(_) => "providers add",
        Verb::ProvidersRemove { .. } => "providers remove",
        Verb::ProvidersDiscover { .. } => "providers discover",
        Verb::ProvidersLogin(_) => "providers login",
        Verb::ProvidersLoginStatus { .. } => "providers login-status",
        Verb::WireDump { .. } => "wire dump",
        Verb::JevStatus(_) => "jev status",
        Verb::JevAsk(_) => "jev ask",
        Verb::JevTriage(_) => "jev triage",
        Verb::ModelsList { .. } => "models list",
        Verb::SessionArchive { .. } => "session archive",
        Verb::SessionDelete { .. } => "session delete",
        Verb::ProjectArchive { .. } => "project archive",
        Verb::ProjectDelete { .. } => "project delete",
        Verb::ProjectMigrate { .. } => "project migrate",
        Verb::ProjectWorktrees { .. } => "project worktrees",
        Verb::ProjectWorktreeGet { .. } => "project worktree get",
        Verb::ProjectWorktreeDiff { .. } => "project worktree diff",
        Verb::ProjectWorktreeIntegrate { .. } => "project worktree integrate",
        Verb::ProjectWorktreeCleanup { .. } => "project worktree cleanup",
        Verb::Delete { .. } => "delete",
        Verb::ProjectGet { .. } => "project get",
        Verb::ProjectModelsGet { .. } => "project models get",
        Verb::ProjectModelsSet { .. } => "project models set",
        Verb::ProjectTree { .. } => "project tree",
        Verb::ProjectTasks { .. } => "project tasks",
        Verb::ProjectChildren { .. } => "project children",
        Verb::ProjectMessages { .. } => "project messages",
        Verb::ProjectSend { .. } => "project send",
        Verb::ProjectChild { action, .. } => match action {
            ProjectChildAction::Pause => "project child pause",
            ProjectChildAction::Resume => "project child resume",
            ProjectChildAction::Interrupt => "project child interrupt",
            ProjectChildAction::Cancel => "project child cancel",
        },
        Verb::FleetList => "fleet list",
        Verb::FleetEnrollWorker { .. } => "fleet enroll-worker",
        Verb::FleetRetireWorker { .. } => "fleet retire",
        Verb::FleetDevices => "fleet devices",
        Verb::FleetPairDevice { .. } => "fleet pair-device",
        Verb::FleetRevokeDevice { .. } => "fleet revoke-device",
        Verb::FleetRotateKeys => "fleet rotate-keys",
        Verb::Pair { .. } => "pair",
    }
}

/// Whether a verb answers without a worker connection.
///
/// `wire dump` reads a file. `jev status` and `jev ask` read the local key file
/// and call the decision model, so they run on a machine that has no worker and no token. `jev
/// triage` reads one session from the worker and is therefore not local.
pub(crate) fn is_local(verb: &Verb) -> bool {
    matches!(
        verb,
        Verb::JevStatus(_) | Verb::JevAsk(_) | Verb::WireDump { .. } | Verb::Pair { .. }
    )
}

/// Whether a verb requires a secure worker connection (`wss://` or loopback
/// `ws://`) that `--allow-insecure-remote` must never bypass.
pub(crate) fn requires_secure_connection(verb: &Verb) -> bool {
    matches!(
        verb,
        Verb::ProvidersLogin(_) | Verb::ProvidersLoginStatus { .. }
    )
}

/// Whether `--json` appears anywhere in the arguments, so a usage error can be
/// reported in the mode the caller asked for even when parsing failed.
pub(crate) fn wants_json(arguments: &[String]) -> bool {
    arguments.iter().any(|argument| argument == "--json")
}

/// The verb a rejected command line named, so its failure envelope can still
/// report which verb failed. Empty when no token names a known verb.
pub(crate) fn named_verb(arguments: &[String]) -> &'static str {
    arguments
        .iter()
        .find(|argument| !argument.starts_with('-'))
        .map(|name| match name.as_str() {
            "doctor" => "doctor",
            "node" => "node",
            "whoami" => "whoami",
            "ls" => "ls",
            "get" => "get",
            "events" => "events",
            "peek" => "peek",
            "run" => "run",
            "send" => "send",
            "answer" => "answer",
            "approve" => "approve",
            "deny" => "deny",
            "stop" => "stop",
            "wait" => "wait",
            "status" => "status",
            "liveness" => "liveness",
            "result" => "result",
            "retention" => "retention",
            "cache" => "cache",
            "providers" => "providers",
            "jev" => "jev",
            "wire" => "wire",
            "models" => "models",
            "delete" => "delete",
            "session" => "session",
            "project" => "project",
            "fleet" => "fleet",
            "pair" => "pair",
            _ => "",
        })
        .unwrap_or("")
}

mod help;
mod parse;

#[cfg(test)]
pub(crate) use help::HELP;
pub(crate) use help::help_text;
pub use parse::{TokenFile, resolve_connect, resolve_token_file};
pub(crate) use parse::{authority_key, expand_home, is_loopback_host, parse, ws_authority};
#[cfg(test)]
pub(crate) use parse::{default_attach_path, derived_name};
