//! The `claude` CLI as a model provider.
//!
//! Claude Code is an agent, not a model: it keeps its own conversation and runs
//! its own tools. So one [`ModelProvider::stream`] call plays one whole Claude
//! Code turn, and Loom's tool executor, approval policy and context assembly
//! have no part in it. The text streams out as the assistant message; what the
//! agent does on the way (tool calls, refusals) streams as reasoning, which a
//! client may show and the transcript does not keep.
//!
//! The CLI runs in the session's working directory, signed in as the account
//! that runs the worker. Nothing here reads that login.
//!
//! The CLI process outlives the turn: it waits in a per-session pool
//! ([`live`]) for the next run, so a background command it started keeps
//! running and the working directory it moved to is kept.
//!
//! A tool the CLI wants approved ends the turn with a
//! [`CLAUDE_CODE_PERMISSION_TOOL`] call, which Loom's own policy and approval
//! prompt judge like any other tool call. The CLI's request stays open in the
//! kept process, and the next run answers it there with the exact input that
//! was asked about, so nothing is replayed. When the process is gone, as after
//! a worker restart, the next turn resumes the CLI's conversation, tells it to
//! retry with that same input, and allows exactly that tool input: a decision
//! lives in the transcript. The directory the shell had moved to is recorded
//! with the decision, so the CLI started again runs the call in the directory
//! it was asked in instead of the session's workspace root. Edits inside the
//! working directory and read-only commands never ask.
//!
//! An approval the CLI then runs nothing for is an error, not a result: the
//! turn fails with the approved call named, instead of completing with the bare
//! "approved" answer that leaves the caller unable to tell whether the call
//! ran.

pub(crate) mod live;

use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

use loom_model::{
    CLAUDE_CODE_PERMISSION_APPROVED, CLAUDE_CODE_PERMISSION_TOOL, UsageLimitWindow, UsageLimits,
};

use loom_harness::{
    ClaudeCodeOptions, ClaudeCodeSession, ClaudeEvent, Next, PermissionDecision, PermissionMode,
};

use super::*;

/// The prefix of a Claude Code model id, before the `--model` alias.
const MODEL_PREFIX: &str = "claude-code:";
/// What a CLI conversation id is prefixed with in
/// [`ModelMessage::provider_session`], so another harness never resumes it.
const SESSION_TAG: &str = "claude-code:";
/// How long the CLI gets to wind a turn down after an interrupt.
pub(crate) const INTERRUPT_GRACE: Duration = Duration::from_secs(5);
/// How often a waiting stream looks at its cancellation token.
pub(crate) const POLL: Duration = Duration::from_millis(200);
/// The longest tool description streamed as reasoning.
const SUMMARY_BYTES: usize = 160;
/// The permission call argument that keeps the CLI's session id.
const CLAUDE_SESSION_ARGUMENT: &str = "claude_session";
/// The permission call argument that keeps the directory the shell was in.
const SHELL_CWD_ARGUMENT: &str = "shell_cwd";
/// The permission call argument that keeps the id of the CLI's own call, so the
/// result it reports after an approval is matched to that approval.
const CLAUDE_TOOL_USE_ARGUMENT: &str = "claude_tool_use";

pub struct ClaudeCodeProvider {
    descriptor: ModelDescriptor,
    binary: PathBuf,
    cwd: Option<PathBuf>,
    /// Where this session's build output belongs, when the instance keeps one.
    build_cache: Option<PathBuf>,
    /// The CLI's own id for the conversation, so later turns continue it.
    claude_session: Option<String>,
    /// The directory the CLI's shell is in, as far as the CLI has reported.
    /// A parked approval records it, so the run that finishes the call starts
    /// the CLI where the call was asked to run.
    shell_cwd: Option<PathBuf>,
    /// How many messages of the request the CLI has already seen, counting the
    /// reply it gave.
    delivered: usize,
}

impl ClaudeCodeProvider {
    pub fn new(descriptor: ModelDescriptor, binary: impl Into<PathBuf>) -> Self {
        Self {
            descriptor,
            binary: binary.into(),
            cwd: None,
            build_cache: None,
            claude_session: None,
            shell_cwd: None,
            delivered: 0,
        }
    }

    pub fn with_workspace(mut self, root: impl Into<PathBuf>) -> Self {
        self.cwd = Some(root.into());
        self
    }

    /// The `--model` alias, or `None` to leave the choice to the CLI.
    fn alias(&self) -> Option<String> {
        self.descriptor
            .id
            .as_str()
            .strip_prefix(MODEL_PREFIX)
            .filter(|alias| *alias != "default")
            .map(str::to_owned)
    }

    /// The prompt for the next turn and the system text to give the CLI.
    ///
    /// A continued conversation needs only the user messages the CLI has not
    /// seen. A fresh one carries what came before as a labelled recap, because
    /// Loom's journal, not the CLI's memory, is the record of the session.
    fn next_prompt(&mut self, request: &ModelRequest) -> (String, Option<String>) {
        if self.claude_session.is_none() && self.delivered == 0 {
            self.restore_parked_session(&request.messages);
        }
        if request.messages.len() < self.delivered {
            // Compaction removed messages the CLI had seen.
            self.claude_session = None;
        }
        let messages = &request.messages;
        let cwd = self.cwd.as_deref();
        if self.claude_session.is_some() {
            let (notes, unanswered) = pending(messages, self.delivered.min(messages.len()), cwd);
            if let Some(prompt) = pending_prompt(&notes, &unanswered) {
                return (prompt, None);
            }
            // Nothing is new, so the reply the last turn counted is not in the
            // transcript: the turn was cancelled or failed before its answer
            // was kept, and the counter is one ahead of the journal. Sending
            // nothing would fail the run, so continue from the journal.
            self.claude_session = None;
        }
        let system = messages
            .iter()
            .filter(|message| message.role == MessageRole::System)
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        // Everything after the last reply is still unanswered: the approval
        // decisions and the user's messages, in the order they came. A message
        // typed while a call waited for approval is one of them, so it reaches
        // the CLI as a message to answer instead of hiding in the history.
        let start = messages
            .iter()
            .rposition(|message| message.role == MessageRole::Assistant)
            .map_or(0, |index| index + 1);
        let (notes, unanswered) = pending(messages, start, cwd);
        let latest = pending_prompt(&notes, &unanswered);
        let recap = messages[..start]
            .iter()
            .filter_map(recap_line)
            .collect::<Vec<_>>()
            .join("\n\n");
        const INTRO: &str = "This conversation has earlier messages, kept here as a transcript.";
        let prompt = match (recap.is_empty(), latest) {
            (true, None) => String::new(),
            // The last kept turn is already a reply, as after a cancelled turn,
            // so the CLI is asked to carry on from it instead of being handed an
            // empty prompt.
            (false, None) => {
                format!("{INTRO} Treat it as history and continue from where it stops.\n\n{recap}")
            }
            (true, Some(latest)) => latest,
            (false, Some(latest)) => format!(
                "{INTRO} Treat it as history and carry on with the latest messages.\n\n{recap}\n\n\
                 {latest}"
            ),
        };
        (prompt, (!system.is_empty()).then_some(system))
    }

    /// Picks up the CLI conversation the last reply left behind.
    ///
    /// A fresh provider knows nothing of the CLI's session, as after a worker
    /// restart. When the last reply in the transcript recorded one, either as
    /// its [`ModelMessage::provider_session`] or in a parked permission call,
    /// the CLI is still at that point, so the run continues it and sends only
    /// what came after: new messages, or a decision and any message typed
    /// meanwhile. A reply from another provider records none, so the CLI is
    /// never resumed past turns it did not see. The directory the shell was in
    /// is picked up from a parked call, so the call runs where it was asked.
    fn restore_parked_session(&mut self, messages: &[ModelMessage]) {
        let Some(index) = messages
            .iter()
            .rposition(|message| message.role == MessageRole::Assistant)
        else {
            return;
        };
        if let Some(id) = messages[index]
            .provider_session
            .as_deref()
            .and_then(|tagged| tagged.strip_prefix(SESSION_TAG))
            .filter(|id| !id.is_empty())
        {
            self.claude_session = Some(id.to_owned());
            self.delivered = index + 1;
        }
        let Some(call) = messages[index]
            .tool_calls
            .iter()
            .find(|call| call.name == CLAUDE_CODE_PERMISSION_TOOL)
        else {
            return;
        };
        if let Some(id) = call
            .arguments
            .get(CLAUDE_SESSION_ARGUMENT)
            .and_then(serde_json::Value::as_str)
        {
            self.claude_session = Some(id.to_owned());
            self.delivered = index + 1;
        }
        if let Some(dir) = call
            .arguments
            .get(SHELL_CWD_ARGUMENT)
            .and_then(serde_json::Value::as_str)
        {
            self.shell_cwd = Some(PathBuf::from(dir));
        }
    }

    /// Tells the runtime which CLI conversation this turn belongs to, so the
    /// reply records it and a provider built after a restart resumes it.
    fn report_session(&self, sink: &mut dyn ModelStreamSink) -> Result<StreamFlow> {
        match &self.claude_session {
            Some(id) => emit(
                sink,
                ModelStreamEvent::ProviderSession {
                    id: format!("{SESSION_TAG}{id}"),
                },
            ),
            None => Ok(StreamFlow::Continue),
        }
    }

    /// Ends the turn with the call that asks the person to approve `tool`.
    fn ask_for_approval(
        &mut self,
        request: &ModelRequest,
        sink: &mut dyn ModelStreamSink,
        (tool, input): (String, serde_json::Value),
        tool_use_id: Option<String>,
    ) -> Result<()> {
        let summary = tool_summary(&tool, &input);
        let mut arguments = serde_json::json!({
            "tool": tool,
            "input": input,
            "summary": summary.trim_start_matches("→ ").trim_end(),
        });
        // The run parks here and its provider is dropped. Keeping the CLI's
        // session id in the transcript lets the provider of the resumed run
        // continue that conversation instead of starting one from a recap.
        if let Some(id) = &self.claude_session {
            arguments[CLAUDE_SESSION_ARGUMENT] = serde_json::Value::String(id.clone());
        }
        // The shell's directory is kept too: a run that has to start a new CLI
        // puts the approved call back in the directory it was asked in, and the
        // note names that directory, which a fresh CLI does not inherit.
        if let Some(dir) = &self.shell_cwd {
            arguments[SHELL_CWD_ARGUMENT] =
                serde_json::Value::String(dir.to_string_lossy().into_owned());
        }
        // The call this approval is about, when this turn saw the CLI make it,
        // so the resume can hold the CLI to reporting its result.
        if let Some(id) = tool_use_id {
            arguments[CLAUDE_TOOL_USE_ARGUMENT] = serde_json::Value::String(id);
        }
        emit(
            sink,
            ModelStreamEvent::ToolCallDelta {
                call: ToolCall {
                    id: ToolCallId::new(),
                    name: CLAUDE_CODE_PERMISSION_TOOL.to_owned(),
                    arguments,
                },
            },
        )?;
        emit(
            sink,
            ModelStreamEvent::Completed {
                reason: FinishReason::ToolCall,
            },
        )?;
        self.delivered = request.messages.len() + 1;
        Ok(())
    }

    /// Where a fresh CLI process starts.
    ///
    /// The directory the shell was in when the last parked call asked comes
    /// first, so an approved command runs where it was asked and not in the
    /// workspace root; a directory that is gone, or that lies outside the
    /// workspace, falls back to the workspace, so a `cd /etc` can never make
    /// another directory the CLI's project root.
    fn spawn_cwd(&self, workspace: &Path) -> PathBuf {
        self.shell_cwd
            .as_deref()
            .filter(|dir| dir.starts_with(workspace) && dir.is_dir())
            .map_or_else(|| workspace.to_path_buf(), Path::to_path_buf)
    }

    /// Follows the CLI's persistent shell when a command moves it.
    ///
    /// Only the directory of a command that begins with a plain `cd` is taken:
    /// a `cd` the shell has to expand, such as one with a variable or a quote,
    /// says nothing for certain, and a wrong directory is worse than none.
    fn track_shell_cwd(&mut self, input: &serde_json::Value) {
        let Some(command) = input.get("command").and_then(serde_json::Value::as_str) else {
            return;
        };
        let Some(target) = led_directory(command) else {
            return;
        };
        let Some(base) = self.shell_cwd.clone().or_else(|| self.cwd.clone()) else {
            return;
        };
        self.shell_cwd = Some(resolve(&base, target));
    }

    /// Where this session's kept process waits: the session's own build cache
    /// when the instance keeps one, else its working directory.
    fn pool_key(&self, cwd: &Path) -> PathBuf {
        self.build_cache
            .clone()
            .unwrap_or_else(|| cwd.to_path_buf())
    }

    /// What a process is started with, apart from its prompt; a kept process
    /// started differently is not reused.
    fn launch(&self, cwd: &Path) -> String {
        format!(
            "{}|{}|{:?}|{:?}",
            self.binary.display(),
            cwd.display(),
            self.alias(),
            self.build_env()
        )
    }

    /// Keeps `live` for the next run, recording what it has seen.
    fn keep(
        &self,
        key: PathBuf,
        mut live: live::Live,
        request: &ModelRequest,
        pending: Option<live::Pending>,
    ) {
        let messages = &request.messages;
        live.claude_session = self.claude_session.clone();
        live.shell_cwd = self.shell_cwd.clone();
        live.anchor = live::Anchor::of(messages, self.delivered);
        live.pending = pending;
        live::put(key, live);
    }

    /// The answer to a call the kept process still waits on, and the user
    /// messages to send once its turn ends.
    ///
    /// The decision answers the request in place, with the input that was
    /// asked about. A person who wrote instead of deciding is not taken to
    /// have approved, and the CLI reads what they wrote with the refusal.
    fn answer(
        &self,
        pending: &live::Pending,
        messages: &[ModelMessage],
    ) -> (PermissionDecision, Vec<String>) {
        let cwd = self.cwd.as_deref();
        let mut decision = None;
        let mut rest = Vec::new();
        for index in self.delivered.min(messages.len())..messages.len() {
            if let Some(decided) = decided_at(messages, index).filter(|decided| {
                decision.is_none() && decided.tool == pending.tool && decided.input == pending.input
            }) {
                decision = Some(decided.approved);
            } else if let Some(text) = unseen_at(messages, index, cwd) {
                rest.push(text);
            }
        }
        let tool = &pending.tool;
        match decision {
            Some(true) => (
                PermissionDecision::Allow {
                    input: pending.input.clone(),
                },
                rest,
            ),
            Some(false) => (
                PermissionDecision::Deny {
                    message: format!(
                        "The user declined {tool} in Loom's approval prompt. Do not run it; \
                         continue another way or say what you need."
                    ),
                },
                rest,
            ),
            None => {
                let mut message = format!(
                    "The user did not approve {tool} in Loom's approval prompt. Do not run it."
                );
                if !rest.is_empty() {
                    message.push_str(" They wrote instead:\n\n");
                    message.push_str(&rest.join("\n\n"));
                }
                (PermissionDecision::Deny { message }, Vec::new())
            }
        }
    }

    fn options(&self, cwd: PathBuf, system: Option<String>) -> ClaudeCodeOptions {
        let mut options = ClaudeCodeOptions::new(cwd);
        options.binary = self.binary.clone();
        options.model = self.alias();
        options.resume = self.claude_session.clone();
        options.permission_mode = PermissionMode::AcceptEdits;
        options.append_system_prompt = system;
        options.env = self.build_env();
        options
    }

    /// The environment the CLI runs builds with.
    ///
    /// The CLI runs its own commands in the session's checkout, so without this
    /// a `cargo build` writes a target directory inside the checkout, where the
    /// instance's build-cache retention cannot reclaim it. Agent builds also
    /// favour small output: full debug info makes a target directory several
    /// times larger, and incremental state is dead weight between turns.
    fn build_env(&self) -> Vec<(String, String)> {
        let mut env = vec![
            ("CARGO_INCREMENTAL".to_owned(), "0".to_owned()),
            ("CARGO_PROFILE_DEV_DEBUG".to_owned(), "0".to_owned()),
        ];
        if let Some(dir) = &self.build_cache {
            env.push((
                "CARGO_TARGET_DIR".to_owned(),
                dir.to_string_lossy().into_owned(),
            ));
        }
        env
    }
}

/// One answered permission call found in a transcript.
pub(crate) struct Decided {
    pub(crate) tool: String,
    pub(crate) input: serde_json::Value,
    /// The CLI's id for the call it asked about, when the asking turn saw it.
    tool_use_id: Option<String>,
    pub(crate) approved: bool,
    /// The directory the CLI's shell was in when the call parked, when the
    /// parked call recorded one.
    shell_cwd: Option<PathBuf>,
}

impl Decided {
    /// What the CLI is told about the decision.
    ///
    /// The note is Loom's, not the person's words, so it says so. It names the
    /// directory the call was asked in, taken from where the shell was when it
    /// parked; a CLI started again does not inherit a directory an earlier
    /// command changed to.
    fn note(&self, cwd: Option<&Path>) -> String {
        let note = if self.approved {
            format!(
                "[Loom] The user approved {} in Loom's approval prompt. Run it again now with \
                 this input: {}",
                self.tool, self.input
            )
        } else {
            format!(
                "[Loom] The user declined {} in Loom's approval prompt. Do not run it; continue \
                 another way or say what you need.",
                self.tool
            )
        };
        match self.shell_cwd.as_deref().or(cwd) {
            Some(dir) => format!(
                "{note}\nThe working directory is {}. The input runs there exactly as it was \
                 approved, with no directory from an earlier command.",
                dir.display()
            ),
            None => note,
        }
    }
}

/// What the message at `index` tells the CLI when it has not seen it: a user
/// message's text, or the note for a permission decision.
pub(crate) fn unseen_at(
    messages: &[ModelMessage],
    index: usize,
    cwd: Option<&Path>,
) -> Option<String> {
    let message = messages.get(index)?;
    match message.role {
        MessageRole::User if !message.content.trim().is_empty() => Some(message.content.clone()),
        MessageRole::User => None,
        _ => decided_at(messages, index).map(|decided| decided.note(cwd)),
    }
}

/// The transcript after `start`, split into what the CLI has to act on and what
/// is still waiting for an answer: the approval notes, and the user's messages.
pub(crate) fn pending(
    messages: &[ModelMessage],
    start: usize,
    cwd: Option<&Path>,
) -> (Vec<String>, Vec<String>) {
    let mut notes = Vec::new();
    let mut unanswered = Vec::new();
    for index in start.min(messages.len())..messages.len() {
        if let Some(decided) = decided_at(messages, index) {
            notes.push(decided.note(cwd));
        } else if let Some(text) = untouched_user_message(messages, index) {
            unanswered.push(text);
        }
    }
    (notes, unanswered)
}

fn untouched_user_message(messages: &[ModelMessage], index: usize) -> Option<String> {
    let message = messages.get(index)?;
    (message.role == MessageRole::User && !message.content.trim().is_empty())
        .then(|| message.content.clone())
}

/// The part of a prompt that asks the CLI to act on what it has not seen.
///
/// The approval notes come first, because the call they name has to be dealt
/// with before anything else; the messages the person typed while the call
/// waited come after, so they are answered rather than read as history.
pub(crate) fn pending_prompt(notes: &[String], unanswered: &[String]) -> Option<String> {
    if notes.is_empty() && unanswered.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if !notes.is_empty() {
        parts.push(notes.join("\n\n"));
    }
    if !unanswered.is_empty() {
        let messages = unanswered.join("\n\n");
        if notes.is_empty() {
            // Nothing waits for a decision, so these are simply the messages to
            // answer.
            parts.push(messages);
        } else {
            let (what, them) = if unanswered.len() == 1 {
                ("this", "it")
            } else {
                ("these", "them")
            };
            parts.push(format!(
                "The person wrote {what} while the call waited for approval. Answer {them} once \
                 you have dealt with that call:\n{messages}"
            ));
        }
    }
    Some(parts.join("\n\n"))
}

/// One message of a recap, or `None` when it carries nothing to recall.
///
/// An assistant turn that only called tools still says which, so the recap
/// shows what was done instead of an empty line. A tool's result is kept to its
/// first line, so the recap says what a call found without replaying it whole.
pub(crate) fn recap_line(message: &ModelMessage) -> Option<String> {
    match message.role {
        MessageRole::User => Some(format!("[User] {}", message.content)),
        MessageRole::Assistant => {
            let text = message.content.trim();
            let lines = (!text.is_empty())
                .then(|| format!("[Assistant] {text}"))
                .into_iter()
                .chain(message.tool_calls.iter().map(|call| {
                    let label = if call.name == CLAUDE_CODE_PERMISSION_TOOL {
                        call_label(
                            call.arguments
                                .get("tool")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("a tool"),
                            call.arguments
                                .get("input")
                                .unwrap_or(&serde_json::Value::Null),
                        )
                    } else {
                        call_label(&call.name, &call.arguments)
                    };
                    format!("[Assistant called {label}]")
                }))
                .collect::<Vec<_>>();
            (!lines.is_empty()).then(|| lines.join("\n"))
        }
        // A decision is carried by the approval note, not by the recap.
        MessageRole::Tool if message.name.as_deref() == Some(CLAUDE_CODE_PERMISSION_TOOL) => None,
        MessageRole::Tool => {
            let result = message.content.trim();
            (!result.is_empty()).then(|| format!("[Tool result] {}", shorten(result)))
        }
        _ => None,
    }
}

/// The permission call a tool message at `index` answers, when it is one.
pub(crate) fn decided_at(messages: &[ModelMessage], index: usize) -> Option<Decided> {
    let answer = messages.get(index)?;
    if answer.role != MessageRole::Tool
        || answer.name.as_deref() != Some(CLAUDE_CODE_PERMISSION_TOOL)
    {
        return None;
    }
    let call = messages[..index]
        .iter()
        .flat_map(|message| message.tool_calls.iter())
        .find(|call| Some(call.id) == answer.tool_call_id)?;
    Some(Decided {
        tool: call
            .arguments
            .get("tool")
            .and_then(serde_json::Value::as_str)?
            .to_owned(),
        input: call
            .arguments
            .get("input")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        tool_use_id: call
            .arguments
            .get(CLAUDE_TOOL_USE_ARGUMENT)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        approved: answer.content.trim() == CLAUDE_CODE_PERMISSION_APPROVED,
        shell_cwd: call
            .arguments
            .get(SHELL_CWD_ARGUMENT)
            .and_then(serde_json::Value::as_str)
            .map(PathBuf::from),
    })
}

/// The directory a command's leading `cd` moves the shell to.
///
/// A plain path only: a target the shell has to expand, such as one with a
/// variable, a quote or a glob, is not followed because the directory it
/// names is not known for certain.
fn led_directory(command: &str) -> Option<&str> {
    let rest = command.trim_start().strip_prefix("cd")?;
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    let target = rest.split(['&', ';', '|', '\n']).next()?.trim();
    let plain = !target.is_empty()
        && !target.starts_with('-')
        && !target.chars().any(|c| {
            matches!(
                c,
                '\'' | '"' | '$' | '`' | '~' | '*' | '?' | '(' | ')' | '\\'
            )
        });
    plain.then_some(target)
}

/// `base` joined with `target`, with `.` and `..` folded away.
fn resolve(base: &Path, target: &str) -> PathBuf {
    let path = Path::new(target);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    let mut folded = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                folded.pop();
            }
            other => folded.push(other),
        }
    }
    folded
}

/// The approvals this turn delivers to the CLI.
///
/// A permission decision recorded after the last reply is an approval the run
/// has not executed: the CLI is told to run that exact call now, so the turn
/// owes its result.
fn approvals_to_run(messages: &[ModelMessage]) -> Vec<Decided> {
    let start = messages
        .iter()
        .rposition(|message| message.role == MessageRole::Assistant)
        .map_or(0, |index| index + 1);
    (start..messages.len())
        .filter_map(|index| decided_at(messages, index))
        .filter(|decided| decided.approved)
        .collect()
}

/// Whether the CLI reported the result of an approved call.
///
/// The CLI emits a call's `tool_use` before asking about it, so the approval
/// keeps that id and the result it reports is matched to it. A CLI that repeats
/// the call in this turn instead reports it in `reported` under a new id.
fn ran(
    decided: &Decided,
    reported: &[(String, String, serde_json::Value)],
    executed: &BTreeSet<String>,
    refused: &BTreeSet<String>,
) -> bool {
    if decided
        .tool_use_id
        .as_ref()
        .is_some_and(|id| executed.contains(id) || refused.contains(id))
    {
        return true;
    }
    reported.iter().any(|(id, tool, input)| {
        *tool == decided.tool
            && *input == decided.input
            && (executed.contains(id) || refused.contains(id))
    })
}

/// Every tool input the person approved so far in this transcript.
pub(crate) fn approved_inputs(messages: &[ModelMessage]) -> Vec<(String, serde_json::Value)> {
    (0..messages.len())
        .filter_map(|index| decided_at(messages, index))
        .filter(|decided| decided.approved)
        .map(|decided| (decided.tool, decided.input))
        .collect()
}

/// The first line of `text`, cut to a length a reasoning line can carry.
pub(crate) fn shorten(text: &str) -> String {
    let mut line = text.lines().next().unwrap_or_default().to_owned();
    if line.len() > SUMMARY_BYTES {
        let mut cut = SUMMARY_BYTES;
        while !line.is_char_boundary(cut) {
            cut -= 1;
        }
        line.truncate(cut);
        line.push('…');
    }
    line
}

/// A short account of a tool call, for the reasoning stream.
pub(crate) fn tool_summary(name: &str, input: &serde_json::Value) -> String {
    format!("→ {}\n", call_label(name, input))
}

/// A tool's name and the one detail of its input that says what it acted on.
pub(crate) fn call_label(name: &str, input: &serde_json::Value) -> String {
    let detail = ["command", "file_path", "path", "pattern", "url", "query"]
        .iter()
        .find_map(|key| input.get(key).and_then(serde_json::Value::as_str))
        .map(shorten)
        .unwrap_or_default();
    if detail.is_empty() {
        name.to_owned()
    } else {
        format!("{name}: {detail}")
    }
}

/// Joins the text of the assistant messages in one Claude Code turn.
///
/// The CLI streams each message's text on its own, and a tool call sits
/// between two messages. Streamed back to back, the second message would start
/// on the last word of the first, so it starts a new paragraph instead.
#[derive(Default)]
pub(crate) struct ReplyText {
    last: Option<char>,
    new_message: bool,
}

impl ReplyText {
    /// The text to emit for one delta of the reply.
    pub(crate) fn delta(&mut self, text: String) -> String {
        if text.is_empty() {
            return text;
        }
        let previous = self.last;
        self.last = text.chars().last();
        if !std::mem::take(&mut self.new_message) {
            return text;
        }
        let gap = match previous {
            None => "",
            Some(_) if text.starts_with('\n') => "",
            Some('\n') => "\n",
            Some(_) => "\n\n",
        };
        format!("{gap}{text}")
    }

    /// Marks that a tool call ended the current message.
    pub(crate) fn tool_call(&mut self) {
        self.new_message = true;
    }

    /// Whether no text was emitted yet.
    pub(crate) fn is_empty(&self) -> bool {
        self.last.is_none()
    }
}

/// A permission request the CLI is still waiting on.
#[derive(Debug, PartialEq)]
pub(crate) struct OpenRequest {
    pub request_id: String,
    pub tool: String,
    pub input: serde_json::Value,
    /// The CLI's id for the call, when the same output reported it.
    pub tool_use_id: Option<String>,
}

/// The last permission request in `events` that the CLI has not withdrawn,
/// with the id of the call it is about when `events` reported that call.
pub(crate) fn unanswered_permission(events: Vec<ClaudeEvent>) -> Option<OpenRequest> {
    let mut open: Option<OpenRequest> = None;
    let mut calls = Vec::new();
    for event in events {
        match event {
            ClaudeEvent::ToolUse {
                id, name, input, ..
            } => calls.push((id, name, input)),
            ClaudeEvent::PermissionRequest {
                request_id,
                tool_name,
                input,
                ..
            } => {
                let tool_use_id = calls
                    .iter()
                    .rev()
                    .find(|(_, name, seen)| *name == tool_name && *seen == input)
                    .map(|(id, _, _)| id.clone());
                open = Some(OpenRequest {
                    request_id,
                    tool: tool_name,
                    input,
                    tool_use_id,
                });
            }
            ClaudeEvent::PermissionCancelled { request_id }
                if open
                    .as_ref()
                    .is_some_and(|open| open.request_id == request_id) =>
            {
                open = None;
            }
            _ => {}
        }
    }
    open
}

pub(crate) fn emit(sink: &mut dyn ModelStreamSink, event: ModelStreamEvent) -> Result<StreamFlow> {
    sink.emit(event)
}

/// The plan limits from a [`ClaudeEvent::RateLimit`], with each window's share
/// as a rounded percentage.
fn usage_limits(
    status: String,
    using_overage: bool,
    windows: Vec<loom_harness::RateLimitWindow>,
    reported_at: u64,
) -> UsageLimits {
    UsageLimits {
        status,
        using_overage,
        reported_at: Some(reported_at),
        windows: windows
            .into_iter()
            .map(|window| UsageLimitWindow {
                name: window.name,
                used_percent: window
                    .utilization
                    .filter(|share| share.is_finite())
                    .map(|share| (share.clamp(0.0, 10.0) * 100.0).round() as u32),
                resets_at: window.resets_at,
                status: window.status,
            })
            .collect(),
    }
}

/// Why the account cannot run this turn, when it cannot.
fn limit_reached_message(limits: &UsageLimits) -> Option<String> {
    if limits.status != "rejected" {
        return None;
    }
    let blocked = limits
        .windows
        .iter()
        .find(|window| window.status.as_deref() == Some("rejected"))
        .or_else(|| limits.windows.first());
    let Some(window) = blocked else {
        return Some("Claude Code usage limit reached".to_owned());
    };
    Some(match window.resets_at {
        Some(at) => format!(
            "Claude Code usage limit reached: the {} window resets {}",
            window.label(),
            wait_until(at)
        ),
        None => format!(
            "Claude Code usage limit reached: the {} window is used up",
            window.label()
        ),
    })
}

/// What a turn that ended with no reply is reported as.
fn empty_turn_message(limits: Option<&UsageLimits>) -> String {
    let used = limits
        .map(|limits| {
            limits
                .windows
                .iter()
                .filter_map(|window| {
                    window
                        .used_percent
                        .map(|percent| format!("the {} window {percent}% used", window.label()))
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    if used.is_empty() {
        "Claude Code ended the turn without a reply".to_owned()
    } else {
        format!("Claude Code ended the turn without a reply; it last reported {used}")
    }
}

/// The wait until `at` in the roughest useful words, such as `in about 3h 12m`.
fn wait_until(at: u64) -> String {
    let now = loom_core::Timestamp::now().as_unix_millis() / 1_000;
    let Some(seconds) = at.checked_sub(now) else {
        return "now".to_owned();
    };
    match seconds {
        0..=90 => "in about a minute".to_owned(),
        seconds if seconds < 3_600 => format!("in about {} minutes", seconds.div_ceil(60)),
        seconds => {
            let (hours, minutes) = (seconds / 3_600, (seconds % 3_600) / 60);
            match minutes {
                0 => format!("in about {hours}h"),
                minutes => format!("in about {hours}h {minutes}m"),
            }
        }
    }
}

/// What a turn first tells the CLI process.
enum Opening {
    /// A new user turn.
    Prompt(String),
    /// The answer to the permission request the kept process waits on.
    Answer(String, PermissionDecision),
}

impl ModelProvider for ClaudeCodeProvider {
    fn descriptor(&self) -> &ModelDescriptor {
        &self.descriptor
    }

    fn bind_workspace(&mut self, root: &Path) {
        self.cwd = Some(root.to_path_buf());
    }

    fn bind_build_cache(&mut self, dir: Option<&Path>) {
        self.build_cache = dir.map(Path::to_path_buf);
    }

    fn stream(
        &mut self,
        request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn ModelStreamSink,
    ) -> Result<()> {
        let cwd = self.cwd.clone().ok_or_else(|| {
            LoomError::invalid_request("Claude Code needs the session's working directory")
        })?;
        if cancel.is_cancelled() {
            // Nothing is started for a turn that is already cancelled; a kept
            // process stays in the pool for the next one.
            return Err(loom_model::cancelled_error());
        }
        let approved = approved_inputs(&request.messages);
        let key = self.pool_key(&cwd);
        let launch = self.launch(&cwd);
        let kept = live::take(&key).and_then(|live| {
            let delivered = live.fits(&launch, &request.messages);
            if delivered.is_none() {
                log::info!(
                    "[claude-code] the kept process does not match this transcript; starting a \
                     new one"
                );
            }
            Some((live, delivered?))
        });
        let reused = kept.is_some();
        // What this provider knew before adopting a kept process; a retry after
        // that process turns out dead starts from it again.
        let prior = (self.claude_session.clone(), self.delivered);
        // The first thing the process is told, and the user messages that wait
        // for the end of its turn.
        let (mut live, opening, mut queued) = match kept {
            Some((mut live, delivered)) => {
                self.claude_session = live.claude_session.clone();
                self.shell_cwd = live.shell_cwd.clone();
                self.delivered = delivered;
                let mut queued = std::mem::take(&mut live.queued);
                match live.pending.take() {
                    Some(pending) => {
                        let (decision, rest) = self.answer(&pending, &request.messages);
                        queued.extend(rest);
                        (live, Opening::Answer(pending.request_id, decision), queued)
                    }
                    None => {
                        // Whatever the CLI said after its last turn, such as a
                        // background command finishing, is not this turn's.
                        let stale = live.session.drain();
                        if !stale.is_empty() {
                            log::debug!(
                                "claude said {} things between turns; they stay in its own \
                                 conversation",
                                stale.len()
                            );
                        }
                        // A turn the CLI started by itself, as when a background
                        // command finished, may have asked for a tool. The CLI
                        // waits for that answer before it reads anything else,
                        // so dropping the request would leave this turn waiting
                        // forever. It becomes this turn's approval instead, and
                        // the new messages follow once the CLI's turn is over.
                        if let Some(OpenRequest {
                            request_id,
                            tool,
                            input,
                            tool_use_id,
                        }) = unanswered_permission(stale)
                        {
                            log::info!(
                                "[claude-code] claude asked to run {tool} between turns; asking \
                                 for approval before sending the new messages"
                            );
                            let (prompt, _) = self.next_prompt(request);
                            if !prompt.trim().is_empty() {
                                queued.insert(0, prompt);
                            }
                            emit(
                                sink,
                                ModelStreamEvent::ReasoningDelta {
                                    text: format!(
                                        "  ? {tool} waits for approval, asked after the last turn\n"
                                    ),
                                },
                            )?;
                            self.ask_for_approval(
                                request,
                                sink,
                                (tool.clone(), input.clone()),
                                tool_use_id,
                            )?;
                            live.queued = queued;
                            self.keep(
                                key,
                                live,
                                request,
                                Some(live::Pending {
                                    request_id,
                                    tool,
                                    input,
                                }),
                            );
                            return Ok(());
                        }
                        let (prompt, _) = self.next_prompt(request);
                        queued.insert(0, prompt);
                        let prompt = queued.join("\n\n");
                        (live, Opening::Prompt(prompt), Vec::new())
                    }
                }
            }
            None => {
                let (prompt, system) = self.next_prompt(request);
                if prompt.trim().is_empty() {
                    return Err(LoomError::invalid_request(
                        "there is no new user message to send to Claude Code",
                    ));
                }
                let session =
                    ClaudeCodeSession::spawn(&self.options(self.spawn_cwd(&cwd), system))?;
                (
                    live::Live::new(session, launch),
                    Opening::Prompt(prompt),
                    Vec::new(),
                )
            }
        };
        if let Opening::Prompt(prompt) = &opening
            && prompt.trim().is_empty()
        {
            self.keep(key, live, request, None);
            return Err(LoomError::invalid_request(
                "there is no new user message to send to Claude Code",
            ));
        }
        let opened = match &opening {
            Opening::Prompt(prompt) => live.session.send_user_message(prompt),
            Opening::Answer(request_id, decision) => {
                live.session.respond_permission(request_id, decision)
            }
        };
        let resuming = !reused && self.claude_session.is_some();
        if let Err(error) = opened {
            if reused {
                // The kept process died in the meantime; start a new one.
                drop(live);
                (self.claude_session, self.delivered) = prior;
                return self.stream(request, cancel, sink);
            }
            if resuming {
                // A rejected resume can exit before the prompt is written.
                log::warn!(
                    "claude could not resume its session, continuing from a recap: {}",
                    live.session.stderr_tail().trim()
                );
                self.claude_session = None;
                return self.stream(request, cancel, sink);
            }
            return Err(error);
        }
        if reused {
            self.report_session(sink)?;
        }
        if let Opening::Answer(_, decision) = &opening {
            let verdict = match decision {
                PermissionDecision::Allow { .. } => "approved",
                PermissionDecision::Deny { .. } => "declined",
            };
            emit(
                sink,
                ModelStreamEvent::ReasoningDelta {
                    text: format!("  ✓ answered in place: {verdict}\n"),
                },
            )?;
        }
        // Whether the process said anything; a rejected resume never does.
        let mut started = false;
        let mut stopping = false;
        let mut stop_deadline = None;
        let mut reply = ReplyText::default();
        let mut usage = TokenUsage::default();
        // The limits the CLI reported during this turn, if any.
        let mut seen_limits: Option<UsageLimits> = None;
        // The approvals this turn hands to the CLI, and the calls the CLI
        // reports while it runs them. An approval whose call produces no result
        // must fail the turn: completing it would answer the caller with the
        // bare "approved" and no sign that the call never ran.
        let awaiting = approvals_to_run(&request.messages);
        let mut reported: Vec<(String, String, serde_json::Value)> = Vec::new();
        let mut executed: BTreeSet<String> = BTreeSet::new();
        // The calls the CLI talked itself out of after the approval reached it,
        // which answers the caller instead of leaving it with "approved".
        let mut refused: BTreeSet<String> = BTreeSet::new();
        loop {
            if !stopping && cancel.is_cancelled() {
                stopping = true;
                stop_deadline = Some(Instant::now() + INTERRUPT_GRACE);
                let _ = live.session.interrupt();
            }
            if stop_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                // The CLI did not wind down in time; dropping it ends it.
                return Err(loom_model::cancelled_error());
            }
            let event = match live.session.next_event(POLL) {
                Next::Idle => continue,
                Next::Exited if reused && !started && !stopping => {
                    log::debug!("the kept claude process exited; starting a new one");
                    drop(live);
                    (self.claude_session, self.delivered) = prior;
                    return self.stream(request, cancel, sink);
                }
                Next::Exited if resuming && !started && !stopping => {
                    // The CLI no longer has the conversation the transcript
                    // recorded, for example after its files were cleared.
                    // Retrying the id would fail every turn, so continue once
                    // from the journal instead. Nothing reached the sink yet.
                    log::warn!(
                        "claude could not resume its session, continuing from a recap: {}",
                        live.session.stderr_tail().trim()
                    );
                    self.claude_session = None;
                    return self.stream(request, cancel, sink);
                }
                // An interrupted CLI may exit instead of reporting a result.
                Next::Exited if stopping => return Err(loom_model::cancelled_error()),
                Next::Exited => {
                    return Err(LoomError::new(
                        ErrorCode::ProviderUnavailable,
                        format!(
                            "claude exited before finishing the turn: {}",
                            live.session.stderr_tail().trim()
                        ),
                        true,
                    ));
                }
                Next::Event(event) => event,
            };
            started = true;
            if stopping {
                if matches!(event, ClaudeEvent::Result(_)) {
                    // The process wound down and stays for the next run.
                    self.keep(key, live, request, None);
                    return Err(loom_model::cancelled_error());
                }
                continue;
            }
            let reasoning = |text: String| ModelStreamEvent::ReasoningDelta { text };
            let flow = match event {
                ClaudeEvent::Init {
                    session_id,
                    cwd: shell_cwd,
                    ..
                } => {
                    self.claude_session = Some(session_id);
                    if let Some(dir) = shell_cwd {
                        self.shell_cwd = Some(dir);
                    }
                    self.report_session(sink)?
                }
                ClaudeEvent::TextDelta {
                    text,
                    parent_tool_use_id: None,
                } => emit(
                    sink,
                    ModelStreamEvent::TextDelta {
                        text: reply.delta(text),
                    },
                )?,
                ClaudeEvent::TextDelta { .. } => StreamFlow::Continue,
                ClaudeEvent::ThinkingDelta { text, .. } => emit(sink, reasoning(text))?,
                ClaudeEvent::ToolUse {
                    id,
                    name,
                    input,
                    parent_tool_use_id,
                    ..
                } => {
                    if parent_tool_use_id.is_none() {
                        reply.tool_call();
                        if name == "Bash" {
                            self.track_shell_cwd(&input);
                        }
                    }
                    reported.push((id, name.clone(), input.clone()));
                    emit(sink, reasoning(tool_summary(&name, &input)))?
                }
                ClaudeEvent::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                    ..
                } => {
                    executed.insert(tool_use_id);
                    if is_error {
                        emit(sink, reasoning(format!("  ✗ {}\n", shorten(&content))))?
                    } else {
                        StreamFlow::Continue
                    }
                }
                ClaudeEvent::PermissionRequest {
                    request_id,
                    tool_name,
                    input,
                    ..
                } => {
                    if approved
                        .iter()
                        .any(|(tool, allowed)| *tool == tool_name && *allowed == input)
                    {
                        live.session.respond_permission(
                            &request_id,
                            &PermissionDecision::Allow { input },
                        )?;
                        emit(sink, reasoning(format!("  ✓ {tool_name} approved\n")))?
                    } else {
                        // The request stays open in the process, which waits
                        // in the pool until the person decides.
                        emit(
                            sink,
                            reasoning(format!("  ? {tool_name} waits for approval\n")),
                        )?;
                        // The call this turn saw, so the approval keeps its id
                        // and the CLI is held to reporting its result.
                        let tool_use_id = reported
                            .last()
                            .filter(|(_, name, seen)| *name == tool_name && *seen == input)
                            .map(|(id, _, _)| id.clone());
                        self.ask_for_approval(
                            request,
                            sink,
                            (tool_name.clone(), input.clone()),
                            tool_use_id,
                        )?;
                        live.queued = queued;
                        self.keep(
                            key,
                            live,
                            request,
                            Some(live::Pending {
                                request_id,
                                tool: tool_name,
                                input,
                            }),
                        );
                        return Ok(());
                    }
                }
                ClaudeEvent::PermissionDenied {
                    tool_use_id,
                    tool_name,
                    ..
                } => {
                    if let Some(id) = tool_use_id {
                        refused.insert(id);
                    }
                    emit(
                        sink,
                        reasoning(format!("  ✗ {tool_name} was not allowed\n")),
                    )?
                }
                ClaudeEvent::Result(summary) => {
                    if summary.is_error {
                        if resuming && reply.is_empty() && reported.is_empty() {
                            // Some CLI releases reject an unknown `--resume` id
                            // with an error result frame instead of exiting
                            // before sending events. Drop the process and retry
                            // once from a transcript recap so the user's
                            // approval and messages are preserved.
                            log::warn!(
                                "claude rejected resuming its session with an error result, \
                                 continuing from a recap: {}",
                                summary.result.as_deref().unwrap_or(&summary.subtype)
                            );
                            drop(live);
                            self.claude_session = None;
                            return self.stream(request, cancel, sink);
                        }
                        self.keep(key, live, request, None);
                        return Err(LoomError::new(
                            ErrorCode::ProviderUnavailable,
                            format!(
                                "Claude Code failed: {}",
                                summary.result.unwrap_or(summary.subtype)
                            ),
                            false,
                        ));
                    }
                    usage.input_tokens += summary.usage.input + summary.usage.cache_creation;
                    usage.output_tokens += summary.usage.output;
                    usage.cached_input_tokens += summary.usage.cache_read;
                    if let Some(id) = summary.session_id.clone() {
                        self.claude_session = Some(id);
                        if reused {
                            self.report_session(sink)?;
                        }
                    }
                    if !queued.is_empty() {
                        // Messages written while a call waited go in now that
                        // the turn they arrived during is over.
                        let next = std::mem::take(&mut queued).join("\n\n");
                        live.session.send_user_message(&next)?;
                        reply.tool_call();
                        continue;
                    }
                    if let Some(unrun) = awaiting
                        .iter()
                        .find(|decided| !ran(decided, &reported, &executed, &refused))
                    {
                        // The approval reached the CLI, which then ended its
                        // turn without running the call. Completing here would
                        // leave the caller with the bare "approved" and no way
                        // to tell that nothing ran, so fail the turn instead.
                        let message = format!(
                            "Claude Code approved {} but reported no execution result: the \
                             approved call did not run",
                            call_label(&unrun.tool, &unrun.input)
                        );
                        self.keep(key, live, request, None);
                        return Err(LoomError::new(
                            ErrorCode::ProviderUnavailable,
                            message,
                            false,
                        ));
                    }
                    if reply.is_empty() {
                        // Nothing reached the stream, so the turn would end with
                        // no message at all. A CLI that kept the reply for its
                        // final message still said something, so stream that;
                        // otherwise say what happened instead of completing
                        // silently, as a blocked account does.
                        let kept = summary
                            .result
                            .as_deref()
                            .map(str::trim)
                            .filter(|text| !text.is_empty());
                        match kept {
                            Some(text) => {
                                emit(
                                    sink,
                                    ModelStreamEvent::TextDelta {
                                        text: text.to_owned(),
                                    },
                                )?;
                            }
                            None => {
                                self.keep(key, live, request, None);
                                return Err(LoomError::new(
                                    ErrorCode::ProviderUnavailable,
                                    empty_turn_message(seen_limits.as_ref()),
                                    false,
                                ));
                            }
                        }
                    }
                    emit(sink, ModelStreamEvent::Usage { usage })?;
                    emit(
                        sink,
                        ModelStreamEvent::Completed {
                            reason: FinishReason::Stop,
                        },
                    )?;
                    // The reply the runtime stores next is one more message.
                    self.delivered = request.messages.len() + 1;
                    self.keep(key, live, request, None);
                    return Ok(());
                }
                ClaudeEvent::RateLimit {
                    status,
                    is_using_overage,
                    windows,
                    ..
                } => {
                    let limits = usage_limits(
                        status,
                        is_using_overage,
                        windows,
                        loom_core::Timestamp::now().as_unix_millis() / 1_000,
                    );
                    let blocked = limit_reached_message(&limits);
                    emit(
                        sink,
                        ModelStreamEvent::Limits {
                            limits: limits.clone(),
                        },
                    )?;
                    seen_limits = Some(limits);
                    if let Some(message) = blocked {
                        // The account cannot run this turn, so fail with the
                        // reason instead of letting the turn end empty.
                        return Err(LoomError::new(
                            ErrorCode::ProviderUnavailable,
                            message,
                            false,
                        ));
                    }
                    StreamFlow::Continue
                }
                ClaudeEvent::PermissionCancelled { .. } | ClaudeEvent::Other { .. } => {
                    StreamFlow::Continue
                }
            };
            if flow == StreamFlow::Stop {
                let _ = live.session.interrupt();
                return Ok(());
            }
        }
    }

    fn health_check(&mut self) -> Result<()> {
        let output = Command::new(&self.binary)
            .arg("--version")
            .output()
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::ProviderUnavailable,
                    format!("could not run '{}': {error}", self.binary.display()),
                    false,
                )
            })?;
        if output.status.success() {
            Ok(())
        } else {
            Err(LoomError::new(
                ErrorCode::ProviderUnavailable,
                format!("'{} --version' failed", self.binary.display()),
                false,
            ))
        }
    }

    fn reset(&mut self) {
        self.claude_session = None;
        self.delivered = 0;
    }
}

#[cfg(test)]
mod tests;
