use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use globset::Glob;
use loom_core::{
    ActionKind, AgentSessionId, ApprovalPolicy, PolicyEvaluation, ProjectWorktreeBaseRefresh,
    ReadOnlyCommandPolicy, Result, Timestamp,
};
pub use loom_model::ToolResult;
use loom_model::{
    CancellationToken, DecisionOption, DecisionProvider, DecisionQuestion, DecisionRequest,
    ToolCall, ToolDefinition,
};
use loom_sessionfs::{Workspace, WorkspaceEdit};
use loom_vcs::{
    BranchPush, GitService, PushReport, RemoteRef, RemoteRefreshReport, RemoteRefsReport,
};
use regex::RegexBuilder;
use scraper::{Html, Selector};
use serde::Deserialize;
use serde::Serialize;

fn run_async<T>(
    future: impl std::future::Future<Output = std::result::Result<T, String>>,
) -> std::result::Result<T, String> {
    let runtime = shared_http_runtime()?;
    match tokio::runtime::Handle::try_current() {
        Err(_) => runtime.block_on(future),
        Ok(current) if current.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| runtime.block_on(future))
        }
        Ok(_) => Err("blocking HTTP request called from a current-thread async runtime".to_owned()),
    }
}

fn shared_http_runtime() -> std::result::Result<&'static tokio::runtime::Runtime, String> {
    static RUNTIME: std::sync::OnceLock<std::result::Result<tokio::runtime::Runtime, String>> =
        std::sync::OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("loom-tools-http")
                .enable_all()
                .build()
                .map_err(|error| format!("could not start the HTTP runtime: {error}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn shared_http_client() -> std::result::Result<reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<std::result::Result<reqwest::Client, String>> =
        std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .build()
                .map_err(|error| format!("could not build the HTTP client: {error}"))
        })
        .clone()
}
use url::Url;

use loom_model::{CLAUDE_CODE_PERMISSION_APPROVED, CLAUDE_CODE_PERMISSION_TOOL};

/// The action kind a Claude Code tool is judged under.
fn claude_code_action_kind(tool: &str) -> ActionKind {
    match tool {
        "Read" | "Glob" | "Grep" | "LS" | "NotebookRead" | "TodoWrite" => ActionKind::Read,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => ActionKind::Write,
        "WebFetch" | "WebSearch" => ActionKind::Network,
        // The tool kinds an ACP harness such as Antigravity names.
        "read" | "search" | "think" => ActionKind::Read,
        "edit" | "delete" | "move" => ActionKind::Write,
        "fetch" => ActionKind::Network,
        _ => ActionKind::Command,
    }
}

/// A server-owned set of tools attached to one agent session. Extensions can
/// expose bounded operations without giving the agent arbitrary backend access.
pub trait ToolExtension: Send + Sync {
    fn definitions(&self) -> Vec<ToolDefinition>;
    fn action_kind(&self, call: &ToolCall) -> Option<ActionKind>;
    fn execute(&self, call: &ToolCall) -> ToolResult;

    /// Identifies a tool call that must be parked by the agent runtime instead
    /// of executed synchronously. The returned key is persisted as part of the
    /// runtime continuation and can be completed by the owning server later.
    /// Implementations must keep this check side-effect free; durable state is
    /// written with the run checkpoint after the runtime parks the call.
    ///
    /// An error means the deferral decision could not be made (for example a
    /// transient persistence failure). The runtime answers the call with that
    /// failure instead of executing it as if no wait were needed.
    fn prepare_deferred(&self, _call: &ToolCall) -> Result<Option<String>> {
        Ok(None)
    }

    /// Explains why this agent cannot report completion yet. Project-aware
    /// extensions use this to keep a manager active while children or reviewed
    /// code results still need attention.
    fn completion_blocker(&self) -> Option<String> {
        None
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolKind {
    ListFiles,
    ReadFile,
    SearchText,
    Glob,
    WebSearch,
    ProposePlan,
    AskUser,
    ClaimGoalReached,
    ApplyPatch,
    RunCommand,
    Decide,
    GitHubListPullRequests,
    GitHubGetPullRequest,
    GitHubGetBranchChecks,
    GitHubCreatePullRequest,
    GitHubPushBranch,
    GitHubListRemoteRefs,
    GitHubFetch,
    GitHubListIssues,
    GitHubListIssueTypes,
    GitHubGetIssue,
    GitHubGetComments,
    GitHubCreateIssue,
    GitHubUpdateIssue,
    GitHubComment,
    GitHubUpdatePullRequest,
    GitHubMarkPullRequestReadyForReview,
    GitHubConvertPullRequestToDraft,
    GitHubAddLabels,
    GitHubRemoveLabels,
}

impl ToolKind {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "list_files" => Some(Self::ListFiles),
            "read_file" => Some(Self::ReadFile),
            "search_text" => Some(Self::SearchText),
            "glob" => Some(Self::Glob),
            "web_search" => Some(Self::WebSearch),
            "propose_plan" => Some(Self::ProposePlan),
            "ask_user" => Some(Self::AskUser),
            "claim_goal_reached" => Some(Self::ClaimGoalReached),
            "apply_patch" => Some(Self::ApplyPatch),
            "run_command" => Some(Self::RunCommand),
            "decide" => Some(Self::Decide),
            "github_list_pull_requests" => Some(Self::GitHubListPullRequests),
            "github_get_pull_request" => Some(Self::GitHubGetPullRequest),
            "github_get_branch_checks" => Some(Self::GitHubGetBranchChecks),
            "github_create_pull_request" => Some(Self::GitHubCreatePullRequest),
            "github_push_branch" => Some(Self::GitHubPushBranch),
            "github_list_remote_refs" => Some(Self::GitHubListRemoteRefs),
            "github_fetch" => Some(Self::GitHubFetch),
            "github_list_issues" => Some(Self::GitHubListIssues),
            "github_list_issue_types" => Some(Self::GitHubListIssueTypes),
            "github_get_issue" => Some(Self::GitHubGetIssue),
            "github_get_comments" => Some(Self::GitHubGetComments),
            "github_create_issue" => Some(Self::GitHubCreateIssue),
            "github_update_issue" => Some(Self::GitHubUpdateIssue),
            "github_comment" => Some(Self::GitHubComment),
            "github_update_pull_request" => Some(Self::GitHubUpdatePullRequest),
            "github_mark_pull_request_ready_for_review" => {
                Some(Self::GitHubMarkPullRequestReadyForReview)
            }
            "github_convert_pull_request_to_draft" => Some(Self::GitHubConvertPullRequestToDraft),
            "github_add_labels" => Some(Self::GitHubAddLabels),
            "github_remove_labels" => Some(Self::GitHubRemoveLabels),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::ListFiles => "list_files",
            Self::ReadFile => "read_file",
            Self::SearchText => "search_text",
            Self::Glob => "glob",
            Self::WebSearch => "web_search",
            Self::ProposePlan => "propose_plan",
            Self::AskUser => "ask_user",
            Self::ClaimGoalReached => "claim_goal_reached",
            Self::ApplyPatch => "apply_patch",
            Self::RunCommand => "run_command",
            Self::Decide => "decide",
            Self::GitHubListPullRequests => "github_list_pull_requests",
            Self::GitHubGetPullRequest => "github_get_pull_request",
            Self::GitHubGetBranchChecks => "github_get_branch_checks",
            Self::GitHubCreatePullRequest => "github_create_pull_request",
            Self::GitHubPushBranch => "github_push_branch",
            Self::GitHubListRemoteRefs => "github_list_remote_refs",
            Self::GitHubFetch => "github_fetch",
            Self::GitHubListIssues => "github_list_issues",
            Self::GitHubListIssueTypes => "github_list_issue_types",
            Self::GitHubGetIssue => "github_get_issue",
            Self::GitHubGetComments => "github_get_comments",
            Self::GitHubCreateIssue => "github_create_issue",
            Self::GitHubUpdateIssue => "github_update_issue",
            Self::GitHubComment => "github_comment",
            Self::GitHubUpdatePullRequest => "github_update_pull_request",
            Self::GitHubMarkPullRequestReadyForReview => {
                "github_mark_pull_request_ready_for_review"
            }
            Self::GitHubConvertPullRequestToDraft => "github_convert_pull_request_to_draft",
            Self::GitHubAddLabels => "github_add_labels",
            Self::GitHubRemoveLabels => "github_remove_labels",
        }
    }

    /// Whether this tool is expected to prompt for approval instead of running
    /// unapproved. Derived from [`ToolKind::action_kind`] so the action
    /// classification is the only place a tool is decided about: only reads are
    /// allowed outright by the default policy, and every other kind is gated by
    /// an approval decision. Destructive tools are the user's decision rather
    /// than a refusal, so this returns `true` for them as well: they prompt
    /// whenever the policy gates that dimension.
    pub const fn requires_approval(self) -> bool {
        // Expressed as "not a read" rather than as a list of kinds, so a kind
        // added later has to be classified as a read to run unapproved.
        !matches!(self.action_kind(), ActionKind::Read)
    }

    pub const fn action_kind(self) -> ActionKind {
        match self {
            Self::ListFiles
            | Self::ReadFile
            | Self::SearchText
            | Self::Glob
            | Self::ProposePlan
            | Self::AskUser
            | Self::ClaimGoalReached
            // A decision is an input to a judgement the agent still makes, never
            // an action: the tool reads a model answer and changes nothing, so
            // it runs under the default policy without a prompt and can never
            // approve or execute anything.
            | Self::Decide => ActionKind::Read,
            Self::WebSearch
            | Self::GitHubListPullRequests
            | Self::GitHubGetPullRequest
            | Self::GitHubListIssues
            | Self::GitHubListIssueTypes
            | Self::GitHubGetIssue
            | Self::GitHubGetComments
            | Self::GitHubGetBranchChecks
            | Self::GitHubListRemoteRefs
            // `github_fetch` contacts the remote and writes only the local
            // `refs/remotes/origin/*` refs, so it publishes nothing and stays a
            // network action rather than a destructive one.
            | Self::GitHubFetch => ActionKind::Network,
            // Destructive classifies an audited, hard-to-reverse action for the
            // user to decide about: the default policy and
            // `ApprovalPolicy::auto_approve` both allow this kind, and a user
            // who wants a gate sets the dimension to `RequireApproval`, which
            // prompts per instance.
            //
            // `github_push_branch` publishes local commits to the origin
            // remote. Published commits can be fetched or mirrored by others
            // before any force-push, so the action is not locally reversible.
            // `github_remove_labels` is a remote DELETE that can drive remote
            // automation, even though the labels themselves can be re-added.
            //
            // `run_command` deliberately stays `Command`: that kind already
            // requires approval by default, and builds and tests are routine,
            // repeatable commands rather than audited hard-to-reverse actions.
            Self::GitHubPushBranch | Self::GitHubRemoveLabels => ActionKind::Destructive,
            Self::GitHubCreatePullRequest
            | Self::GitHubCreateIssue
            | Self::GitHubUpdateIssue
            | Self::GitHubComment
            | Self::GitHubUpdatePullRequest
            | Self::GitHubMarkPullRequestReadyForReview
            | Self::GitHubConvertPullRequestToDraft
            | Self::GitHubAddLabels => ActionKind::Write,
            Self::ApplyPatch => ActionKind::Write,
            Self::RunCommand => ActionKind::Command,
        }
    }
}

const DEFAULT_WEB_SEARCH_MAX_RESULTS: usize = 5;
const MAX_WEB_SEARCH_RESULTS: usize = 10;
const MAX_WEB_SEARCH_QUERY_BYTES: usize = 2048;
const MAX_WEB_SEARCH_TITLE_BYTES: usize = 512;
const MAX_WEB_SEARCH_SNIPPET_BYTES: usize = 2 * 1024;
const MAX_WEB_SEARCH_URL_BYTES: usize = 4 * 1024;
const MAX_WEB_SEARCH_BODY_BYTES: u64 = 1024 * 1024;
const WEB_SEARCH_TIMEOUT: Duration = Duration::from_secs(15);
const WEB_SEARCH_ENDPOINT_ENV: &str = "LOOM_WEB_SEARCH_ENDPOINT";
const DEFAULT_WEB_SEARCH_ENDPOINT: &str = "https://html.duckduckgo.com/html/";

/// Default tool result budget. Keeping both ends of an oversized result matters
/// for build logs, where the failing summary is usually at the tail.
const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Upper bound for the truncation marker so the final result cannot exceed the
/// configured budget.
const TRUNCATION_MARKER_RESERVE: usize = 64;

const DEFAULT_SEARCH_MAX_RESULTS: usize = 100;
const MAX_SEARCH_MAX_RESULTS: usize = 1_000;
const DEFAULT_SEARCH_CONTEXT_LINES: usize = 0;
const MAX_SEARCH_CONTEXT_LINES: usize = 5;

const DEFAULT_LIST_MAX_ENTRIES: usize = 1_000;
const MAX_LIST_MAX_ENTRIES: usize = 10_000;
const MAX_LIST_DEPTH: usize = 32;
/// Cap for a scoped (single-subtree) listing used by search and glob tools.
const MAX_SCOPED_LIST_ENTRIES: usize = 100_000;

/// Hard wall-clock limit for one command. The limit covers the wait for the
/// exit status, so a command that never finishes cannot pin an agent run. A
/// call may lower or raise it with `timeout_ms`.
const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 30_000;
const MIN_COMMAND_TIMEOUT_MS: u64 = 100;
const MAX_COMMAND_TIMEOUT_MS: u64 = 600_000;
/// Poll interval while waiting for a child process to exit.
const COMMAND_POLL_INTERVAL: Duration = Duration::from_millis(10);
/// How long the stdout and stderr pipes may keep delivering output after the
/// command exited or was killed.
///
/// A command that backgrounds a process hands its pipes to a descendant that
/// can outlive the shell and hold them open for the rest of its life, which is
/// why the drain is bounded instead of following every writer to its end.
const COMMAND_OUTPUT_DRAIN_GRACE: Duration = Duration::from_millis(250);
/// How long an output reader gets to stop and hand over the bytes it already
/// read once the drain grace is over.
const COMMAND_READER_STOP_GRACE: Duration = Duration::from_millis(100);
/// How long an output reader waits for more bytes before it re-checks whether
/// it must stop.
const COMMAND_READER_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// How long a killed command gets to report its exit status before the call
/// gives up on it.
const COMMAND_REAP_GRACE: Duration = Duration::from_secs(2);
/// Read size used by the output readers.
const COMMAND_OUTPUT_CHUNK_BYTES: usize = 8_192;

mod command;
mod definitions;
mod github;
mod web_search;

use command::*;
use definitions::*;
pub use definitions::{session_directory_instructions, tool_definitions, tool_guidance};
#[cfg(test)]
use github::*;
use web_search::*;
pub use web_search::{
    HtmlSearchProvider, WebSearchProvider, WebSearchRequest, WebSearchResponse, WebSearchResult,
};

#[derive(Clone)]
pub struct ToolExecutor {
    root: PathBuf,
    /// Session-relative directory relative tool paths and the default command
    /// working directory resolve in.
    working_directory: Option<String>,
    max_output_bytes: usize,
    workspace: Workspace,
    web_search_provider: Option<Arc<dyn WebSearchProvider>>,
    /// The decision model this run may ask for an advisory choice. `None` means
    /// the run has no decision model configured, and the `decide` tool is then
    /// not advertised at all.
    decision_provider: Option<Arc<dyn DecisionProvider>>,
    github_token: Option<String>,
    github_write_enabled: bool,
    /// Whether the connected account holds the repository-scoped credential a
    /// private repository needs. `None` means the server did not report it.
    github_repository_access: Option<bool>,
    github_api_base: String,
    extension: Option<Arc<dyn ToolExtension>>,
    /// Per-session Cargo target directory, when the server owns a build cache.
    build_cache: Option<PathBuf>,
    /// Whether a command that provably only reads is classified as a read
    /// action instead of a command action. Disabled unless the operator opted
    /// in, so the default policy gates every command.
    read_only_commands: ReadOnlyCommandPolicy,
    /// Whether this run is served by Claude Code, whose harness carries a
    /// permission decision back to the CLI through a tool call. A run served by
    /// any other model cannot act on that call, so it is not executed there.
    claude_code_permissions: bool,
}

impl ToolExecutor {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self> {
        let workspace = Workspace::open(AgentSessionId::new(), root)?;
        Ok(Self::new_with_workspace(workspace))
    }

    pub fn new_with_workspace(workspace: Workspace) -> Self {
        let root = workspace.root().to_owned();
        let working_directory = attached_working_directory(&workspace);
        Self {
            root,
            working_directory,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            workspace,
            web_search_provider: None,
            decision_provider: None,
            github_token: None,
            github_write_enabled: false,
            github_repository_access: None,
            github_api_base: DEFAULT_GITHUB_API_BASE.to_owned(),
            extension: None,
            build_cache: None,
            read_only_commands: ReadOnlyCommandPolicy::disabled(),
            claude_code_permissions: false,
        }
    }

    /// Enables the tool call that carries a permission decision to Claude Code.
    ///
    /// Only a run served by the Claude Code harness has anything to carry the
    /// decision to. Elsewhere the call is unknown, so a model that imitates the
    /// calls in an earlier Claude Code transcript is told so instead of being
    /// handed an approval that stands in for a result.
    pub fn with_claude_code_permissions(mut self, enabled: bool) -> Self {
        self.claude_code_permissions = enabled;
        self
    }

    /// Enables or disables the decision carrier after construction, for a run
    /// that switches to a model served elsewhere.
    pub fn set_claude_code_permissions(&mut self, enabled: bool) {
        self.claude_code_permissions = enabled;
    }

    /// Lets a command that provably only reads be evaluated under the read
    /// dimension of the approval policy instead of the command dimension.
    ///
    /// The caller is the operator opt-in: the default keeps every command a
    /// command, and an enabled policy only moves the commands the allowlist in
    /// [`loom_core::ReadOnlyCommandPolicy`] recognises. A classified call is
    /// still executed by this executor as the same program with the same
    /// arguments; the classification decides only whether it needs approval.
    pub fn with_read_only_commands(mut self, policy: ReadOnlyCommandPolicy) -> Self {
        self.read_only_commands = policy;
        self
    }

    /// Directs this session's Cargo build output to a Loom-owned cache
    /// directory instead of the checkout, so the artifacts can be reclaimed
    /// when the session is archived or deleted.
    pub fn with_build_cache_root(mut self, root: Option<PathBuf>) -> Self {
        self.build_cache = root.map(|root| root.join(self.workspace.session_id().to_string()));
        self
    }

    pub fn with_web_search_provider(mut self, provider: Arc<dyn WebSearchProvider>) -> Self {
        self.web_search_provider = Some(provider);
        self
    }

    /// Enables the read-only `decide` tool for this run. Without a provider the
    /// tool is not advertised, so a run without a decision model never sees it.
    pub fn with_decision_provider(mut self, provider: Arc<dyn DecisionProvider>) -> Self {
        self.decision_provider = Some(provider);
        self
    }

    pub fn with_github_token(mut self, token: Option<String>) -> Self {
        self.github_token = token.filter(|token| !token.trim().is_empty());
        self
    }

    /// Enables the opt-in GitHub write tools (pushing branches and creating
    /// pull requests). Disabled by default.
    pub fn with_github_write_access(mut self, enabled: bool) -> Self {
        self.github_write_enabled = enabled;
        self
    }

    /// States whether the connected account is authorized for repository
    /// access, which is what a private repository needs and is a separate fact
    /// from the write grant.
    pub fn with_github_repository_access(mut self, enabled: bool) -> Self {
        self.github_repository_access = Some(enabled);
        self
    }

    /// Refreshes the GitHub token, write grant, and repository-access fact on an
    /// already-built executor so a settings change takes effect for the next
    /// agent step.
    pub fn set_github_access(
        &mut self,
        token: Option<String>,
        write_access: bool,
        repository_access: bool,
    ) {
        self.github_token = token.filter(|token| !token.trim().is_empty());
        self.github_write_enabled = write_access;
        self.github_repository_access = Some(repository_access);
    }

    pub fn with_extension(mut self, extension: Arc<dyn ToolExtension>) -> Self {
        self.extension = Some(extension);
        self
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        let mut definitions = tool_definitions();
        let github_connected = self.github_token.is_some();
        // Advertise only the GitHub tools this session can actually use. Every
        // GitHub tool needs a connected account; the push tool additionally
        // requires the opt-in write grant. Creating and updating issues, pull
        // requests, comments, and labels stay advertised once connected (with
        // their existing write approval) and are refused at execution time when
        // the grant is missing.
        definitions.retain(|definition| match ToolKind::from_name(&definition.name) {
            Some(
                ToolKind::GitHubListPullRequests
                | ToolKind::GitHubGetPullRequest
                | ToolKind::GitHubListIssues
                | ToolKind::GitHubListIssueTypes
                | ToolKind::GitHubGetIssue
                | ToolKind::GitHubGetComments
                | ToolKind::GitHubGetBranchChecks
                | ToolKind::GitHubListRemoteRefs
                | ToolKind::GitHubFetch
                | ToolKind::GitHubCreatePullRequest
                | ToolKind::GitHubCreateIssue
                | ToolKind::GitHubUpdateIssue
                | ToolKind::GitHubComment
                | ToolKind::GitHubUpdatePullRequest
                | ToolKind::GitHubMarkPullRequestReadyForReview
                | ToolKind::GitHubConvertPullRequestToDraft
                | ToolKind::GitHubAddLabels
                | ToolKind::GitHubRemoveLabels,
            ) => github_connected,
            Some(ToolKind::GitHubPushBranch) => github_connected && self.github_write_enabled,
            // A decision model is optional per run, so the tool it backs is
            // advertised only when a provider is configured. A run without one
            // does not see the tool at all.
            Some(ToolKind::Decide) => self.decision_provider.is_some(),
            _ => true,
        });
        if let Some(extension) = &self.extension {
            let mut names = definitions
                .iter()
                .map(|definition| definition.name.clone())
                .collect::<BTreeSet<_>>();
            definitions.extend(
                extension
                    .definitions()
                    .into_iter()
                    .filter(|definition| names.insert(definition.name.clone())),
            );
        }
        definitions
    }

    pub fn action_kind(&self, call: &ToolCall) -> Option<ActionKind> {
        if call.name == CLAUDE_CODE_PERMISSION_TOOL && self.claude_code_permissions {
            let tool = call
                .arguments
                .get("tool")
                .and_then(serde_json::Value::as_str);
            return Some(claude_code_action_kind(tool.unwrap_or_default()));
        }
        match ToolKind::from_name(&call.name) {
            Some(ToolKind::RunCommand) => Some(self.run_command_kind(call)),
            Some(kind) => Some(kind.action_kind()),
            None => self
                .extension
                .as_ref()
                .and_then(|extension| extension.action_kind(call)),
        }
    }

    /// The action kind one `run_command` call is evaluated under.
    ///
    /// `run_command` is the one tool whose kind depends on its call: a disabled
    /// read-only policy keeps it a command, and an enabled one moves only the
    /// calls the allowlist recognises to `Read`. A call whose arguments do not
    /// have the shape the tool executes is never a read, so a malformed call
    /// cannot slip past approval and only fail afterwards.
    fn run_command_kind(&self, call: &ToolCall) -> ActionKind {
        let Some(command) = call
            .arguments
            .get("command")
            .and_then(serde_json::Value::as_str)
        else {
            return ActionKind::Command;
        };
        let args = match call.arguments.get("args") {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(serde_json::Value::Array(args)) => {
                let mut collected = Vec::with_capacity(args.len());
                for arg in args {
                    let Some(arg) = arg.as_str() else {
                        return ActionKind::Command;
                    };
                    collected.push(arg.to_owned());
                }
                collected
            }
            Some(_) => return ActionKind::Command,
        };
        self.read_only_commands.classify(command, &args)
    }

    /// Whether this call may join the concurrent batch of read-only calls in a
    /// model turn.
    ///
    /// A command classified as a read still runs in model order and on its own:
    /// commands can touch shared state even when they only read (`git status`
    /// refreshes the index stat cache), and a caller reading the transcript sees
    /// the calls in the order the model made them.
    pub fn joins_read_batch(&self, call: &ToolCall) -> bool {
        self.action_kind(call)
            .is_some_and(|kind| kind == ActionKind::Read)
            && ToolKind::from_name(&call.name) != Some(ToolKind::RunCommand)
    }

    /// Returns the stable continuation key for an extension tool that must
    /// suspend the current agent run. Built-in tools are always synchronous.
    pub fn prepare_deferred(&self, call: &ToolCall) -> Result<Option<String>> {
        if ToolKind::from_name(&call.name).is_some() {
            return Ok(None);
        }
        let Some(extension) = self
            .extension
            .as_ref()
            .filter(|extension| extension.action_kind(call).is_some())
        else {
            return Ok(None);
        };
        extension.prepare_deferred(call)
    }

    /// Returns a server-owned completion blocker supplied by the active tool
    /// extension, if any.
    pub fn completion_blocker(&self) -> Option<String> {
        self.extension
            .as_ref()
            .and_then(|extension| extension.completion_blocker())
    }

    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    pub fn policy_evaluation(
        &self,
        call: &ToolCall,
        policy: &ApprovalPolicy,
    ) -> Option<loom_core::PolicyEvaluation> {
        self.action_kind(call)
            .map(|action| PolicyEvaluation::evaluate(policy, action, &call.name))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The Cargo target directory this session's commands build into, when the
    /// instance keeps one.
    pub fn build_cache_root(&self) -> Option<&Path> {
        self.build_cache.as_deref()
    }

    /// Real host paths of directories attached to this session's workspace.
    ///
    /// Agent harnesses that run outside Loom's tool executor (such as `agy acp`)
    /// can add these with `--add-dir` so their own tools can read and edit them.
    pub fn attached_directories(&self) -> Vec<PathBuf> {
        let Ok(mounts) = self.workspace.mounted_directories() else {
            return Vec::new();
        };
        let mut dirs: Vec<PathBuf> = mounts
            .into_iter()
            .map(|(_, target)| target)
            .filter(|dir| dir.is_dir())
            .collect();
        dirs.sort();
        dirs.dedup();
        dirs
    }

    pub fn workspace_root(&self) -> &Path {
        &self.root
    }

    /// The session-relative directory the tools work in, when the session has
    /// exactly one attached local directory.
    ///
    /// Relative paths and the default command working directory resolve in
    /// it, so a session that was started for one folder writes there instead
    /// of at Loom's private session root.
    pub fn working_directory(&self) -> Option<&str> {
        self.working_directory.as_deref()
    }

    /// The session-relative path a tool path names.
    ///
    /// A relative path is resolved inside the working directory, unless it
    /// already names a path inside it. An absolute path, and a path that tries
    /// to leave the root, is returned untouched so the resolver reports its
    /// own error instead of the path silently moving under the working
    /// directory.
    ///
    /// Scoping is idempotent, so a caller can keep the scoped path for its own
    /// bookkeeping and hand it to [`Self::resolve_relative`], which scopes it
    /// again.
    fn scoped_path(&self, relative: &str) -> String {
        let Some(working_directory) = self.working_directory.as_deref() else {
            return relative.to_owned();
        };
        let path = Path::new(relative);
        if path.is_absolute()
            || path
                .components()
                .any(|component| matches!(component, Component::ParentDir | Component::Prefix(_)))
        {
            return relative.to_owned();
        }
        let mut cleaned = PathBuf::new();
        for component in path.components() {
            if let Component::Normal(component) = component {
                cleaned.push(component);
            }
        }
        if cleaned.as_os_str().is_empty() {
            return working_directory.to_owned();
        }
        if cleaned.starts_with(working_directory) {
            return cleaned.to_string_lossy().replace('\\', "/");
        }
        Path::new(working_directory)
            .join(&cleaned)
            .to_string_lossy()
            .replace('\\', "/")
    }

    /// The directory a tool works in when its caller names none: the attached
    /// working directory, or otherwise the session filesystem root.
    fn default_directory(&self) -> PathBuf {
        self.resolve_relative(".")
            .unwrap_or_else(|_| self.root.clone())
    }

    pub fn execute(&self, call: &ToolCall) -> ToolResult {
        self.execute_with_cancel(call, &CancellationToken::new())
    }

    /// Executes a tool, allowing a caller to cancel long-running process tools.
    ///
    /// Only tools that spawn external commands observe the token; other tools
    /// run to completion. A cancelled command is terminated together with its
    /// process group and reported as a failed result.
    pub fn execute_with_cancel(&self, call: &ToolCall, cancel: &CancellationToken) -> ToolResult {
        if call.name == CLAUDE_CODE_PERMISSION_TOOL {
            if !self.claude_code_permissions {
                return ToolResult::failure(
                    call,
                    format!(
                        "unknown tool '{}': it carries a permission decision to Claude Code and \
                         does nothing for this model",
                        call.name
                    ),
                );
            }
            return ToolResult {
                tool_call_id: call.id,
                name: call.name.clone(),
                success: true,
                output: CLAUDE_CODE_PERMISSION_APPROVED.to_owned(),
            };
        }
        let Some(kind) = ToolKind::from_name(&call.name) else {
            return self
                .extension
                .as_ref()
                .filter(|extension| extension.action_kind(call).is_some())
                .map_or_else(
                    || ToolResult::failure(call, format!("unknown tool '{}'", call.name)),
                    |extension| extension.execute(call),
                );
        };

        match kind {
            ToolKind::ListFiles => self.list_files(call),
            ToolKind::ReadFile => self.read_file(call),
            ToolKind::SearchText => self.search_text(call),
            ToolKind::Glob => self.glob(call),
            ToolKind::WebSearch => self.web_search(call),
            ToolKind::ProposePlan | ToolKind::AskUser | ToolKind::ClaimGoalReached => {
                ToolResult::failure(
                    call,
                    "control tool is handled by the agent runtime and cannot be executed directly",
                )
            }
            ToolKind::ApplyPatch => self.apply_patch(call),
            ToolKind::RunCommand => self.run_command(call, cancel),
            ToolKind::Decide => self.decide(call, cancel),
            ToolKind::GitHubListPullRequests => self.github_list_pull_requests(call),
            ToolKind::GitHubGetPullRequest => self.github_get_pull_request(call),
            ToolKind::GitHubGetBranchChecks => self.github_get_branch_checks(call),
            ToolKind::GitHubCreatePullRequest => self.github_create_pull_request(call),
            ToolKind::GitHubPushBranch => self.github_push_branch(call),
            ToolKind::GitHubListRemoteRefs => self.github_list_remote_refs(call),
            ToolKind::GitHubFetch => self.github_fetch(call),
            ToolKind::GitHubListIssues => self.github_list_issues(call),
            ToolKind::GitHubListIssueTypes => self.github_list_issue_types(call),
            ToolKind::GitHubGetIssue => self.github_get_issue(call),
            ToolKind::GitHubGetComments => self.github_get_comments(call),
            ToolKind::GitHubCreateIssue => self.github_create_issue(call),
            ToolKind::GitHubUpdateIssue => self.github_update_issue(call),
            ToolKind::GitHubComment => self.github_comment(call),
            ToolKind::GitHubUpdatePullRequest => self.github_update_pull_request(call),
            ToolKind::GitHubMarkPullRequestReadyForReview => {
                self.github_set_pull_request_draft_state(call, false)
            }
            ToolKind::GitHubConvertPullRequestToDraft => {
                self.github_set_pull_request_draft_state(call, true)
            }
            ToolKind::GitHubAddLabels => self.github_add_labels(call),
            ToolKind::GitHubRemoveLabels => self.github_remove_labels(call),
        }
    }

    fn list_files(&self, call: &ToolCall) -> ToolResult {
        let arguments: ListFilesArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let relative = self.scoped_path(arguments.path.as_deref().unwrap_or("."));
        let relative = relative.as_str();
        let path = match self.resolve_relative(relative) {
            Ok(path) => path,
            Err(error) => return ToolResult::failure(call, error),
        };
        let depth = match arguments.depth {
            Some(depth) if depth == 0 || depth as usize > MAX_LIST_DEPTH => {
                return ToolResult::failure(
                    call,
                    format!("depth must be between 1 and {MAX_LIST_DEPTH}"),
                );
            }
            Some(depth) => Some(depth as usize),
            None => None,
        };
        let matcher = match compile_glob(arguments.glob.as_deref()) {
            Ok(matcher) => matcher,
            Err(error) => return ToolResult::failure(call, error),
        };
        let max_entries = match parse_limit(
            arguments.max_entries,
            DEFAULT_LIST_MAX_ENTRIES,
            MAX_LIST_MAX_ENTRIES,
            "max_entries",
        ) {
            Ok(max_entries) => max_entries,
            Err(error) => return ToolResult::failure(call, error),
        };
        let (mut files, truncated) =
            match self.collect_files(&path, relative, depth, matcher.as_ref(), max_entries) {
                Ok(collected) => collected,
                Err(error) => return ToolResult::failure(call, error),
            };
        files.sort();
        let mut output = files.join("\n");
        if truncated {
            output.push_str(&format!(
                "\n[... showing first {max_entries} entries; add a glob, lower depth, or narrow the path ...]"
            ));
        }
        ToolResult::success(call, self.limit_output(output))
    }

    fn read_file(&self, call: &ToolCall) -> ToolResult {
        let arguments: ReadFileArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let path = match self.resolve_relative(&arguments.path) {
            Ok(path) => path,
            Err(error) => return ToolResult::failure(call, error),
        };
        const MAX_READ_FILE_BYTES: u64 = 16 * 1024 * 1024;
        if let Ok(metadata) = fs::metadata(&path)
            && metadata.len() > MAX_READ_FILE_BYTES
        {
            return ToolResult::failure(
                call,
                format!(
                    "'{}' is {} bytes, exceeding the {} MiB read limit",
                    arguments.path,
                    metadata.len(),
                    MAX_READ_FILE_BYTES / (1024 * 1024)
                ),
            );
        }
        let contents = match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) => {
                return ToolResult::failure(
                    call,
                    format!("could not read '{}': {error}", arguments.path),
                );
            }
        };
        let total_lines = contents.lines().count();
        if arguments.line_start.is_none() && arguments.line_end.is_none() {
            if contents.len() <= self.max_output_bytes {
                return ToolResult::success(call, contents);
            }
            let note = format!(
                "\n[file has {total_lines} lines; read a section with line_start and line_end]"
            );
            let budget = self.max_output_bytes.saturating_sub(note.len());
            let mut output = truncate_middle(&contents, budget);
            output.push_str(&note);
            return ToolResult::success(call, output);
        }
        let start = arguments.line_start.unwrap_or(1).max(1);
        let end = arguments
            .line_end
            .map_or(total_lines as u64, |end| end.min(total_lines as u64));
        let ranged = contents
            .lines()
            .enumerate()
            .filter(|(index, _)| {
                let number = *index as u64 + 1;
                number >= start && number <= end
            })
            .map(|(index, line)| format!("{}:{}", index + 1, line))
            .collect::<Vec<_>>()
            .join("\n");
        let note = if end < total_lines as u64 {
            format!(
                "\n[showing lines {start}-{end} of {total_lines}; continue with line_start={}]",
                end + 1
            )
        } else {
            String::new()
        };
        let budget = self.max_output_bytes.saturating_sub(note.len());
        let mut output = truncate_middle(&ranged, budget);
        output.push_str(&note);
        ToolResult::success(call, output)
    }

    fn search_text(&self, call: &ToolCall) -> ToolResult {
        let arguments: SearchTextArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        if arguments.query.is_empty() {
            return ToolResult::failure(call, "search query must not be empty");
        }
        let relative = self.scoped_path(arguments.path.as_deref().unwrap_or("."));
        let relative = relative.as_str();
        let path = match self.resolve_relative(relative) {
            Ok(path) => path,
            Err(error) => return ToolResult::failure(call, error),
        };
        let context = arguments
            .context
            .unwrap_or(DEFAULT_SEARCH_CONTEXT_LINES)
            .min(MAX_SEARCH_CONTEXT_LINES);
        let max_results = match parse_limit(
            arguments.max_results,
            DEFAULT_SEARCH_MAX_RESULTS,
            MAX_SEARCH_MAX_RESULTS,
            "max_results",
        ) {
            Ok(max_results) => max_results,
            Err(error) => return ToolResult::failure(call, error),
        };
        let matcher = match SearchMatcher::new(
            &arguments.query,
            arguments.regex.unwrap_or(false),
            arguments.case_sensitive.unwrap_or(true),
        ) {
            Ok(matcher) => matcher,
            Err(error) => return ToolResult::failure(call, error),
        };
        match self.collect_matches(
            &path,
            relative,
            &matcher,
            arguments.glob.as_deref(),
            context,
            max_results,
        ) {
            Ok(output) => ToolResult::success(call, self.limit_output(output)),
            Err(error) => ToolResult::failure(call, error),
        }
    }

    fn glob(&self, call: &ToolCall) -> ToolResult {
        let arguments: GlobArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        if arguments.pattern.trim().is_empty() {
            return ToolResult::failure(call, "glob pattern must not be empty");
        }
        let relative = self.scoped_path(arguments.path.as_deref().unwrap_or("."));
        let relative = relative.as_str();
        let path = match self.resolve_relative(relative) {
            Ok(path) => path,
            Err(error) => return ToolResult::failure(call, error),
        };
        let matcher = match compile_glob(Some(&arguments.pattern)) {
            Ok(Some(matcher)) => matcher,
            Ok(None) => return ToolResult::failure(call, "glob pattern must not be empty"),
            Err(error) => return ToolResult::failure(call, error),
        };
        let max_entries = match parse_limit(
            arguments.max_entries,
            DEFAULT_LIST_MAX_ENTRIES,
            MAX_LIST_MAX_ENTRIES,
            "max_entries",
        ) {
            Ok(max_entries) => max_entries,
            Err(error) => return ToolResult::failure(call, error),
        };
        let mut files = Vec::new();
        let mut truncated = false;
        let entries = match self.workspace.list(relative, None, MAX_SCOPED_LIST_ENTRIES) {
            Ok(entries) => entries,
            Err(error) => return ToolResult::failure(call, error.message),
        };
        for entry in entries {
            if entry.kind != loom_sessionfs::WorkspaceEntryKind::File {
                continue;
            }
            match self.entry_in_scope(&entry.path, relative, &path) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => return ToolResult::failure(call, error),
            }
            if !matcher.is_match(Path::new(&entry.path)) {
                continue;
            }
            if files.len() >= max_entries {
                truncated = true;
                break;
            }
            files.push(entry.path);
        }
        files.sort();
        let mut output = files.join("\n");
        if truncated {
            output.push_str(&format!(
                "\n[... showing first {max_entries} entries; narrow the pattern or path ...]"
            ));
        }
        ToolResult::success(call, self.limit_output(output))
    }

    fn web_search(&self, call: &ToolCall) -> ToolResult {
        let arguments: WebSearchArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let query = arguments.query.trim();
        if query.is_empty() {
            return ToolResult::failure(call, "search query must not be empty");
        }
        if query.len() > MAX_WEB_SEARCH_QUERY_BYTES {
            return ToolResult::failure(
                call,
                format!("search query must be at most {MAX_WEB_SEARCH_QUERY_BYTES} bytes"),
            );
        }
        let max_results = arguments
            .max_results
            .unwrap_or(DEFAULT_WEB_SEARCH_MAX_RESULTS);
        if !(1..=MAX_WEB_SEARCH_RESULTS).contains(&max_results) {
            return ToolResult::failure(
                call,
                format!("max_results must be between 1 and {MAX_WEB_SEARCH_RESULTS}"),
            );
        }
        let domains = match normalize_domains(arguments.domains) {
            Ok(domains) => domains,
            Err(error) => return ToolResult::failure(call, error),
        };
        let request = WebSearchRequest {
            query: query.to_owned(),
            max_results,
            domains,
        };
        let provider = match self.web_search_provider() {
            Ok(provider) => provider,
            Err(error) => return ToolResult::failure(call, error),
        };
        match provider.search(&request) {
            Ok(response) => match serde_json::to_string_pretty(&response) {
                Ok(output) => ToolResult::success(call, self.limit_output(output)),
                Err(error) => ToolResult::failure(
                    call,
                    format!("could not encode web search results: {error}"),
                ),
            },
            Err(error) => ToolResult::failure(call, error),
        }
    }

    fn web_search_provider(&self) -> std::result::Result<Arc<dyn WebSearchProvider>, String> {
        if let Some(provider) = &self.web_search_provider {
            return Ok(Arc::clone(provider));
        }
        let provider = match std::env::var(WEB_SEARCH_ENDPOINT_ENV) {
            Ok(endpoint) => HtmlSearchProvider::new(endpoint)?,
            Err(_) => HtmlSearchProvider::default(),
        };
        Ok(Arc::new(provider))
    }

    fn apply_patch(&self, call: &ToolCall) -> ToolResult {
        let arguments: ApplyPatchArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let edits = match arguments.edits() {
            Ok(edits) => edits,
            Err(error) => return ToolResult::failure(call, error),
        };
        let path = self.scoped_path(&arguments.path);
        let mut diffs = Vec::with_capacity(edits.len());
        for (old_text, new_text) in edits {
            match self.apply_single_edit(&path, old_text, new_text) {
                Ok(diff) => diffs.push(diff),
                Err(error) => return ToolResult::failure(call, error),
            }
        }
        let summary = if diffs.len() == 1 {
            format!("updated {path}")
        } else {
            format!("updated {path} ({} edits)", diffs.len())
        };
        ToolResult::success(
            call,
            self.limit_output(format!("{summary}\n{}", diffs.join("\n"))),
        )
    }

    fn apply_single_edit(
        &self,
        path: &str,
        old_text: String,
        new_text: String,
    ) -> std::result::Result<String, String> {
        let current_file = match self.workspace.read_file(path) {
            Ok(file) => file,
            Err(error) if error.code == loom_core::ErrorCode::NotFound => {
                loom_sessionfs::SessionFilesystemFile {
                    session_id: self.workspace.session_id(),
                    path: path.to_owned(),
                    content: String::new(),
                    revision: String::new(),
                }
            }
            Err(error) => return Err(error.message),
        };
        match self.workspace.apply_edit(WorkspaceEdit {
            path: path.to_owned(),
            old_text,
            new_text,
            expected_revision: if current_file.revision.is_empty() {
                None
            } else {
                Some(current_file.revision)
            },
        }) {
            Ok(result) => Ok(result.diff),
            Err(error) => Err(error.message),
        }
    }

    fn run_command(&self, call: &ToolCall, cancel: &CancellationToken) -> ToolResult {
        let arguments: RunCommandArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        if arguments.command.trim().is_empty() {
            return ToolResult::failure(call, "command must not be empty");
        }
        let timeout_ms = arguments.timeout_ms.unwrap_or(DEFAULT_COMMAND_TIMEOUT_MS);
        if !(MIN_COMMAND_TIMEOUT_MS..=MAX_COMMAND_TIMEOUT_MS).contains(&timeout_ms) {
            return ToolResult::failure(
                call,
                format!(
                    "timeout_ms must be between {MIN_COMMAND_TIMEOUT_MS} and {MAX_COMMAND_TIMEOUT_MS}"
                ),
            );
        }
        let cwd = match arguments.cwd.as_deref().map_or_else(
            || Ok(self.default_directory()),
            |cwd| self.resolve_relative(cwd),
        ) {
            Ok(cwd) => cwd,
            Err(error) => return ToolResult::failure(call, error),
        };
        let output = match self.execute_command(
            &arguments.command,
            &arguments.args,
            &cwd,
            timeout_ms,
            cancel,
        ) {
            Ok(output) => output,
            Err(error) => return ToolResult::failure(call, error),
        };
        let text = self.limit_output(output.render());
        if output.success() {
            ToolResult::success(call, text)
        } else {
            ToolResult::failure(call, text)
        }
    }

    /// Asks the decision model for one choice per closed question.
    ///
    /// The answer is advisory: this tool reads a model answer and changes
    /// nothing, so a decision failure is a failed tool result the agent can
    /// report, never a panic or a failed run.
    fn decide(&self, call: &ToolCall, cancel: &CancellationToken) -> ToolResult {
        let Some(provider) = &self.decision_provider else {
            return ToolResult::failure(call, "the decide tool is not enabled for this run");
        };
        let arguments: DecideArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let request = arguments.into_request();
        // A model can ignore a JSON schema, so the request is checked before it
        // is sent and a malformed call is reported in the caller's own words.
        if let Err(error) = request.validate() {
            return ToolResult::failure(
                call,
                format!("invalid arguments for '{}': {error}", call.name),
            );
        }
        let response = match provider.decide(&request, cancel) {
            Ok(response) => response,
            Err(error) => return ToolResult::failure(call, error.message),
        };
        let Ok(answers) = serde_json::to_value(&response.answers) else {
            return ToolResult::failure(call, "the decision answers could not be encoded");
        };
        // The model and usage are part of the durable result: the run counts
        // Jev's tokens from this result (`loom_model::decision_result_usage`),
        // and the transcript still says which Jev answered after a reload. The
        // run strips both before the chat model reads the result.
        ToolResult::success(
            call,
            serde_json::json!({
                "answers": answers,
                "model": response.model,
                "usage": response.usage,
            })
            .to_string(),
        )
    }

    fn execute_command(
        &self,
        program: &str,
        args: &[String],
        cwd: &Path,
        timeout_ms: u64,
        cancel: &CancellationToken,
    ) -> std::result::Result<CommandOutput, String> {
        let mut command =
            loom_core::build_tool_command(program, args, loom_core::tool_memory_limit_bytes());
        command
            .current_dir(cwd)
            // Commands must never block waiting for terminal input.
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // A `PATH` that misses the system directories makes an installed
        // program look absent, so the command gets a baseline `PATH` unless the
        // inherited one already covers it.
        if let Some(path) = loom_core::child_path() {
            command.env("PATH", path);
        }
        // Build output belongs to the session cache, not the checkout, so
        // archiving or deleting the session reclaims it.
        if let Some(build_cache) = &self.build_cache {
            command.env("CARGO_TARGET_DIR", build_cache);
        }
        // A build's size is bounded the same way whoever runs it: no debug info
        // and no incremental state keeps a target directory to what the agent
        // needs to compile, at the cost of backtrace symbols.
        command
            .env("CARGO_INCREMENTAL", "0")
            .env("CARGO_PROFILE_DEV_DEBUG", "0");
        // Run the command in its own process group so a timeout can terminate
        // the whole tree instead of only the direct child.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
            // A build or test run must not starve the worker that serves
            // clients on the same machine, or a slow response looks like a
            // lost connection. The whole process tree inherits the lower CPU
            // priority.
            // SAFETY: the closure calls only async-signal-safe syscalls
            // (`setpriority` and `/proc/self/oom_score_adj` write).
            unsafe {
                command.pre_exec(|| {
                    libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                    loom_core::apply_current_oom_score_adj(loom_core::CHILD_TOOL_OOM_SCORE_ADJ);
                    Ok(())
                });
            }
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("could not start '{program}': {error}"))?;
        // The leader's pid names the process group the command and its
        // descendants belong to.
        #[cfg(unix)]
        let group = child.id();
        let cap = self.max_output_bytes.max(1);
        let stdout_capture = OutputCapture::new(cap);
        let stderr_capture = OutputCapture::new(cap);
        if let Some(stdout) = child.stdout.take() {
            spawn_output_reader(Arc::clone(&stdout_capture), stdout);
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_output_reader(Arc::clone(&stderr_capture), stderr);
        }
        let captures = [&stdout_capture, &stderr_capture];
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let status: Option<std::process::ExitStatus>;
        let mut timed_out = false;
        let mut cancelled = false;
        loop {
            // A user interrupt or pause cancels the token; terminate the whole
            // process group promptly so a blocking command never pins the run.
            if cancel.is_cancelled() {
                cancelled = true;
                terminate_command(&mut child);
                status = reap_command(&mut child);
                break;
            }
            match child.try_wait() {
                Ok(Some(exit)) => {
                    status = Some(exit);
                    break;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        timed_out = true;
                        terminate_command(&mut child);
                        status = reap_command(&mut child);
                        break;
                    }
                    thread::sleep(COMMAND_POLL_INTERVAL);
                }
                Err(error) => {
                    terminate_command(&mut child);
                    let _ = reap_command(&mut child);
                    return Err(format!("could not wait for '{program}': {error}"));
                }
            }
        }
        // Collect the output the command produced. The reader threads end at the
        // pipe's end of file, which a backgrounded descendant can postpone
        // indefinitely, so every wait here is bounded.
        let mut complete =
            wait_for_captures(&captures, Instant::now() + COMMAND_OUTPUT_DRAIN_GRACE);
        if !complete {
            // A descendant still holds the pipes. Killing the group closes them
            // when the descendant stayed in it, so the readers get the same
            // grace to reach the end of the stream.
            #[cfg(unix)]
            kill_process_group(group);
            complete = wait_for_captures(&captures, Instant::now() + COMMAND_OUTPUT_DRAIN_GRACE);
        }
        if !complete {
            // A descendant that detached with `setsid` survives the group kill
            // and holds the pipes for as long as it lives, so the readers are
            // stopped instead of followed to the end of its life.
            for capture in captures {
                capture.stop();
            }
            let _ = wait_for_captures(&captures, Instant::now() + COMMAND_READER_STOP_GRACE);
        }
        let (stdout, stdout_truncated) = stdout_capture.take();
        let (stderr, stderr_truncated) = stderr_capture.take();
        if cancelled {
            return Err("command was cancelled".to_owned());
        }
        Ok(CommandOutput {
            status,
            stdout,
            stderr,
            stdout_truncated: stdout_truncated || !complete,
            stderr_truncated: stderr_truncated || !complete,
            timed_out,
            timeout_ms,
            output_incomplete: !complete,
        })
    }

    /// Resolves a tool path to an absolute path inside the session.
    ///
    /// A relative path is scoped to the working directory first, so every tool
    /// that resolves a path this way works in the attached directory without
    /// repeating the scope itself.
    fn resolve_relative(&self, relative: &str) -> std::result::Result<PathBuf, String> {
        let relative = self.scoped_path(relative);
        let relative = relative.as_str();
        let path = Path::new(relative);
        if path.is_absolute() {
            let resolved = fs::canonicalize(path)
                .map_err(|error| format!("could not resolve '{}': {error}", relative))?;
            let mounted = self
                .workspace
                .mounted_directories()
                .map_err(|error| error.message)?;
            if !resolved.starts_with(&self.root)
                && !mounted
                    .iter()
                    .any(|(_, source)| resolved.starts_with(source))
            {
                return Err(format!(
                    "path '{}' must stay inside the workspace root",
                    relative
                ));
            }
            return Ok(resolved);
        }
        self.workspace
            .resolve_path(relative, false)
            .map_err(|error| error.message)
    }

    /// True when a workspace entry is inside the requested path, either through
    /// a relative prefix or through a mounted directory resolved to an absolute
    /// path.
    fn entry_in_scope(
        &self,
        entry_path: &str,
        requested_relative: &str,
        requested_path: &Path,
    ) -> std::result::Result<bool, String> {
        if requested_relative == "." || Path::new(entry_path).starts_with(requested_relative) {
            return Ok(true);
        }
        let child = self
            .workspace
            .resolve_path(entry_path, false)
            .map_err(|error| error.message)?;
        Ok(child.starts_with(requested_path))
    }

    fn collect_files(
        &self,
        requested_path: &Path,
        requested_relative: &str,
        depth: Option<usize>,
        glob: Option<&globset::GlobMatcher>,
        max_entries: usize,
    ) -> std::result::Result<(Vec<String>, bool), String> {
        let mut files = Vec::new();
        let mut truncated = false;
        for entry in self
            .workspace
            .list(requested_relative, None, MAX_SCOPED_LIST_ENTRIES)
            .map_err(|error| error.message)?
        {
            if entry.kind != loom_sessionfs::WorkspaceEntryKind::File {
                continue;
            }
            if !self.entry_in_scope(&entry.path, requested_relative, requested_path)? {
                continue;
            }
            if depth.is_some_and(|depth| entry_depth(&entry.path, requested_relative) > depth) {
                continue;
            }
            if glob.is_some_and(|glob| !glob.is_match(Path::new(&entry.path))) {
                continue;
            }
            if files.len() >= max_entries {
                truncated = true;
                break;
            }
            files.push(entry.path);
        }
        Ok((files, truncated))
    }

    fn collect_matches(
        &self,
        requested_path: &Path,
        requested_relative: &str,
        matcher: &SearchMatcher,
        glob: Option<&str>,
        context: usize,
        max_results: usize,
    ) -> std::result::Result<String, String> {
        let glob = compile_glob(glob)?;
        let mut rendered = Vec::new();
        let mut matched = 0usize;
        let mut truncated = false;
        for entry in self
            .workspace
            .list(requested_relative, None, MAX_SCOPED_LIST_ENTRIES)
            .map_err(|error| error.message)?
        {
            if entry.kind != loom_sessionfs::WorkspaceEntryKind::File {
                continue;
            }
            if !self.entry_in_scope(&entry.path, requested_relative, requested_path)? {
                continue;
            }
            let child_relative = Path::new(&entry.path);
            if glob
                .as_ref()
                .is_some_and(|glob| !glob.is_match(child_relative))
            {
                continue;
            }
            let path = self
                .workspace
                .resolve_path(&entry.path, false)
                .map_err(|error| error.message)?;
            const MAX_SEARCH_FILE_BYTES: u64 = 8 * 1024 * 1024;
            if fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_SEARCH_FILE_BYTES) {
                continue;
            }
            let contents = match fs::read_to_string(&path) {
                Ok(contents) => contents,
                Err(error) if error.kind() == std::io::ErrorKind::InvalidData => continue,
                Err(error) => {
                    return Err(format!(
                        "could not read '{}': {error}",
                        child_relative.display()
                    ));
                }
            };
            let lines = contents.lines().collect::<Vec<_>>();
            let indices = lines
                .iter()
                .enumerate()
                .filter(|(_, line)| matcher.is_match(line))
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            if indices.is_empty() {
                continue;
            }
            let remaining = max_results.saturating_sub(matched);
            let take = indices.len().min(remaining);
            rendered.extend(render_file_matches(
                &entry.path,
                &lines,
                &indices[..take],
                context,
            ));
            matched += take;
            if take < indices.len() {
                truncated = true;
                break;
            }
            if matched >= max_results {
                truncated = true;
                break;
            }
        }
        let mut output = rendered.join("\n");
        if truncated {
            output.push_str(&format!(
                "\n[... stopped at {max_results} matches; refine the query or raise max_results ...]"
            ));
        }
        Ok(output)
    }

    fn limit_output(&self, output: String) -> String {
        truncate_middle(&output, self.max_output_bytes)
    }
}

fn entry_depth(entry_path: &str, requested_relative: &str) -> usize {
    let entry = Path::new(entry_path);
    let relative = if requested_relative == "." {
        entry
    } else {
        entry.strip_prefix(requested_relative).unwrap_or(entry)
    };
    relative
        .components()
        .filter(|component| matches!(component, std::path::Component::Normal(_)))
        .count()
}

fn render_file_matches(
    path: &str,
    lines: &[&str],
    indices: &[usize],
    context: usize,
) -> Vec<String> {
    let matched = indices.iter().copied().collect::<BTreeSet<_>>();
    let mut intervals: Vec<(usize, usize)> = Vec::new();
    for &index in indices {
        let start = index.saturating_sub(context);
        let end = index
            .saturating_add(context)
            .min(lines.len().saturating_sub(1));
        match intervals.last_mut() {
            Some(last) if start <= last.1.saturating_add(1) => last.1 = last.1.max(end),
            _ => intervals.push((start, end)),
        }
    }
    let mut output = Vec::new();
    for (start, end) in intervals {
        for (index, line) in lines.iter().enumerate().take(end + 1).skip(start) {
            let separator = if matched.contains(&index) { ':' } else { '-' };
            output.push(format!("{path}{separator}{}{separator}{line}", index + 1));
        }
    }
    output
}

#[derive(Debug)]
enum SearchMatcher {
    Literal {
        needle: String,
        case_sensitive: bool,
    },
    Regex(regex::Regex),
}

impl SearchMatcher {
    fn new(query: &str, regex: bool, case_sensitive: bool) -> std::result::Result<Self, String> {
        if regex {
            let matcher = RegexBuilder::new(query)
                .case_insensitive(!case_sensitive)
                .build()
                .map_err(|error| format!("invalid regular expression '{query}': {error}"))?;
            Ok(Self::Regex(matcher))
        } else if case_sensitive {
            Ok(Self::Literal {
                needle: query.to_owned(),
                case_sensitive,
            })
        } else {
            Ok(Self::Literal {
                needle: query.to_lowercase(),
                case_sensitive,
            })
        }
    }

    fn is_match(&self, line: &str) -> bool {
        match self {
            Self::Literal {
                needle,
                case_sensitive: true,
            } => line.contains(needle),
            Self::Literal {
                needle,
                case_sensitive: false,
            } => line.to_lowercase().contains(needle),
            Self::Regex(regex) => regex.is_match(line),
        }
    }
}

fn compile_glob(
    pattern: Option<&str>,
) -> std::result::Result<Option<globset::GlobMatcher>, String> {
    pattern
        .map(|pattern| {
            Glob::new(pattern)
                .map(|glob| glob.compile_matcher())
                .map_err(|error| format!("invalid glob '{pattern}': {error}"))
        })
        .transpose()
}

fn parse_limit(
    value: Option<usize>,
    default: usize,
    max: usize,
    name: &str,
) -> std::result::Result<usize, String> {
    let value = value.unwrap_or(default);
    if value == 0 || value > max {
        return Err(format!("{name} must be between 1 and {max}"));
    }
    Ok(value)
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// Truncate to a byte budget while preserving both ends. Build and test output
/// usually puts the meaningful summary at the tail, so a head-only cut hides
/// the signal that tells the model whether the command passed.
fn truncate_middle(output: &str, max_bytes: usize) -> String {
    if output.len() <= max_bytes {
        return output.to_owned();
    }
    if max_bytes <= TRUNCATION_MARKER_RESERVE {
        return output[..floor_char_boundary(output, max_bytes)].to_owned();
    }
    let available = max_bytes - TRUNCATION_MARKER_RESERVE;
    let head_budget = available - available / 3;
    let tail_budget = available - head_budget;
    let head_end = floor_char_boundary(output, head_budget);
    let tail_start = ceil_char_boundary(output, output.len() - tail_budget);
    if tail_start <= head_end {
        return output[..floor_char_boundary(output, max_bytes)].to_owned();
    }
    let omitted = tail_start - head_end;
    let marker = format!("\n[... {omitted} bytes omitted ...]\n");
    let mut result = String::with_capacity(head_end + marker.len() + (output.len() - tail_start));
    result.push_str(&output[..head_end]);
    result.push_str(&marker);
    result.push_str(&output[tail_start..]);
    result
}

fn parse_arguments<T: for<'de> Deserialize<'de>>(
    call: &ToolCall,
) -> std::result::Result<T, String> {
    serde_json::from_value(call.arguments.clone())
        .map_err(|error| format!("invalid arguments for '{}': {error}", call.name))
}

#[cfg(test)]
mod helper_tests;
#[cfg(test)]
mod tests;
