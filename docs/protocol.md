# Communication protocol

The protocol is a public boundary between the frontend and backend, even when
both run in one process. It must be deterministic, inspectable, versioned,
and testable without a UI.

## Transport strategy

Use a transport abstraction with these initial implementations:

| Mode | Preferred transport | Fallback |
| --- | --- | --- |
| Native client and a worker | WebSocket over loopback TCP | None: the client never embeds a backend |
| Browser client and local/remote backend | WebSocket over HTTP(S) | HTTP request/stream endpoints where required by a host |
| Native client and remote backend | QUIC when deployment supports it | WebSocket or HTTP/2-compatible stream |

The protocol payload is independent of the transport. The WebSocket adapter
(`loom-server::WebSocketTransport`) carries binary frames; in-process clients
use the same typed envelopes without encoding them. There is one wire format at
a time: a client that does not speak it is refused at the handshake, so a worker
and its clients upgrade together. The
[wire optimization plan](wire-optimization-plan.md) records the measurements
behind the format.

## Wire format

Protocol 13.0. A client offers the WebSocket subprotocol `loom.binary.v1`, next
to its `loom.bearer.<token>` entry when it has one, and the listener selects it.
A handshake without it is answered with HTTP 426 and `unsupported_protocol`; a
text message closes the connection. Envelopes and events carry no
`protocol_version`: the handshake and `Negotiate` fix it once per connection.

| Bytes | Content |
| --- | --- |
| 0 | format version, `1` |
| 1 | flags; `0x01`: the body is zstd compressed |
| 2-5 | decoded body length, big endian |
| 6- | MessagePack with named fields and back-references |

- The dictionary starts as the published table in
  `crates/loom-protocol/src/wire/table.rs`. Each literal string or binary value
  of 2-64 bytes is appended to it, up to 4096 entries. A repeat is the byte
  `0xc1` followed by the entry index as LEB128. The table is part of format
  version 1; changing it needs a new version.
- A body of 4 KiB or more is compressed when that saves at least a tenth. The
  browser client decompresses but does not compress.
- Frame limits apply to the decoded length. Decoding never produces more than
  the declared length.
- Session-scoped event lists carry `session_id` once, and per entry only for an
  entry of another session. Workspace feeds keep it on every entry.
- Bodies are written with `rmp_serde` and read with `wire::de`, which accepts
  the same shapes: structs as maps of field names, `None` and unit as nil, a
  unit struct as an empty array, a unit variant as its name, other variants as
  a one-entry map, and bytes as binary. Nesting is limited to 128 levels.
- A sidebar reads the source of many sessions with one `ListSessionSources`
  request rather than two requests per session (12.1), and the projects those
  sessions belong to with one `GetProjectSnapshotsForSessions` request rather
  than one per row (12.2).
- `loom-cli wire dump <file>` renders a captured frame as JSON. The wire itself
  has no JSON mode.
- `crates/loom-protocol/tests/fixtures/wire` fixes the encoding of a recorded
  corpus.

## Protocol requirements

- Request IDs and typed responses.
- Server events with monotonically increasing sequence numbers.
- Session IDs and resumable subscriptions.
- Heartbeats, deadlines, cancellation, and backpressure.
- Capability and protocol-version negotiation.
- Compression for large payloads, without compressing already-compressed data.
- Chunked file, model, terminal, and tool-output streams.
- Idempotency keys for retryable mutations.
- Structured errors with stable codes and user-facing context.
- Authentication and authorization before workspace or provider capabilities
  are exposed.
- Redaction rules for secrets in logs and event history.

## Workspace, session, and repository ownership

The target domain model separates organization from execution:

- A `Workspace` groups sessions and workspace-level settings. It has an ID
  and lifecycle independent of any local directory or Git repository.
- An `AgentSession` belongs to a workspace and has an isolated filesystem
  root on its backend. The host path is backend-internal and is not returned
  to remote clients. This defines filesystem ownership and path scope; it
  does not by itself guarantee OS-level process sandboxing. A session delegated
  inside a project that keeps no Git checkout instead works in the project
  root's filesystem root, so its requests address the files the manager and its
  siblings see, and its durable record names that shared directory as its root.
- A session may attach zero or more repository sources. Each attachment
  identifies a source, requested revision, and stable relative checkout path
  within that root. The backend materializes a session-owned clone or
  worktree; mutable working trees are not shared between sessions, except that
  agents of a project without a checkout read and write the same project
  workspace. `AttachSessionDirectory` and `DetachSessionDirectory` are refused
  for such an agent and stay with the session that owns the workspace, the
  project root.
- File, process, terminal, checkpoint, change, and VCS operations are scoped
  to a session. Repository paths are interpreted relative to that session's
  checkout, while root-relative paths can address files elsewhere in the
  session filesystem.

The protocol exposes workspace lifecycle/list operations,
workspace-scoped session listing/creation, and session-scoped repository
attachment and filesystem operations. Workspace IDs are independent of paths
and repository IDs. The contract includes `DiscoverCapabilities`,
`ClientFrame`/`ServerFrame` codec types, and `SessionEventsSnapshot`.
Version compatibility is major-version based: a client may negotiate a newer
minor version within the same major, while an incompatible major returns the
existing `unsupported_protocol` error. Deployments must ensure or force clients
to upgrade; old-client forward compatibility is not supported. Major 12 is the
binary wire change; no release decodes the 11.x JSON frames.

Approval policies are scoped to an agent session. Session snapshots
include the effective approval policy and the session's `auto_approve_actions`
preference; the session-scoped `SetSessionApprovalPolicy` request updates both
for subsequent runs. A run resolves its policy once, when it is created, and
evaluates every step against that pinned copy, which the run snapshot reports in
its `approval_policy` field (absent for runs recorded before it was reported),
so a client can compare it with the session's own policy. A policy denial states
that pin and what changes it, and the `SetSessionApprovalPolicy` response reports
the scope the change applies in (`applies_from: "next_run"`), because a run that
is already executing keeps the decision it started with.

A session snapshot also carries an optional `goal`, the trimmed, non-empty text
that states what the session is for. The session-scoped `SetAgentSessionGoal`
request sets it and returns the updated snapshot as
`AgentSessionGoalChanged`. The same request with no goal (`goal: null`) clears
it, so clearing is explicit rather than an empty string; blank or over-long
text is still rejected before any state change, and an archived session or an
unknown session ID is rejected without a partial update. A goal change is
journalled as `AgentSessionGoalChanged`, which carries no goal when the goal was
cleared, so a connected client removes or replaces the goal it shows. A session
gains a goal only through this request: a run's task is never promoted into a
goal. The goal is stated on every model request, which keeps it outside the
compactable transcript and across a restart that resumes the run, and the
durable session record is re-read before each model turn, so a goal changed
while a run executes reaches that run's next turn instead of waiting for a new
run.

A run with a goal is goal-driven. Its request advertises `claim_goal_reached`,
a control tool answered by the runtime, and no other tool use is needed for it.
A turn that ends without a claim is answered with a bounded continuation that
tells the agent to continue or claim; after the continuation budget the run
completes with a summary that says the goal was not claimed, so an unproductive
model cannot loop. A run blocked on `ask_user` stays resumable as usual. A goal
cleared during a run stops driving it at the next model turn, and a clear leaves
the run's task text untouched. The root session's goal is the project goal, and
the manager is told it owns it. Protocol 11.12 adds the field, request, response,
and event; 11.13 adds clearing with a null goal. A snapshot written before the
field existed still decodes with no goal.

The WebSocket service authenticates during the HTTP upgrade using a bearer
token supplied in the `Authorization` header, or in a `loom.bearer.<token>`
subprotocol for browser clients that cannot set handshake headers, then
creates an authenticated view of the existing in-process connection. Each request re-checks the token so revocation takes effect
without restarting the service. Capability negotiation is intersected with the token grant, and every
workspace/session/run request is checked against the token's explicit scope.
A worker that allows GitHub sign-in also accepts an upgrade with no credential
at all; that connection is pre-login and may only sign in, as described under
[multi-user sessions](#multi-user-sessions).

The backend should journal enough event metadata to replay the current
projection after reconnecting, while avoiding unbounded memory growth. A
client that falls behind must be able to request a fresh snapshot and resume
from a known sequence.

Workspace-scoped `GetSessionEvents` requests require the
`SubscribeWorkspaceEvents` capability. The server returns typed workspace
event responses for these requests; it does not fall back to a session-only
response shape.

Workspace-scoped `GetSessionEvents` requests from capable clients return `WorkspaceEvents` when the
cursor is current and `WorkspaceEventsSnapshot` when the client must resync.
Their entries are a union of session event envelopes and workspace event
envelopes. Workspace rename and configuration
revision changes carry a workspace ID directly and never use a synthetic
session ID. The workspace sequence is shared with session events so clients can
resume one ordered workspace feed.

The server retains a bounded event journal per session and per workspace (4096
events each by default). If a session-specific cursor is older than the
retained range, `GetSessionEvents` returns `SessionEventsSnapshot` with the
current session projection, retained events, the oldest available sequence, and
the latest sequence. The client must replace its projection and resume from the
latest sequence in the response. Requests with a stable `RequestId` are
idempotent for retryable mutations; the bounded idempotency cache is persisted
with durable backend state.

A session events read merges adjacent text and reasoning deltas of one message
into a single event carrying their concatenated text, under the last
delta's sequence. The journal still records every delta, so the transcript a
client rebuilds is identical; a page carries far more text, and a subscription
sends far fewer frames. A merged event carries at most 16 KiB of text, so one
event can never outgrow a response frame, and only deltas of the same run,
message, session, and protocol version merge.

### Session lifecycle feed

A client that lists a workspace's sessions has to follow another client's
changes to that catalog: a session `loom-cli` or a second client creates,
renames, re-states, restores, or archives. The workspace-scoped feed above
carries those events, but it also carries every session's streamed transcript,
which no session list renders, so following it from an idle client would
download every run of the workspace.

`GetWorkspaceSessionEvents` is the same workspace-scoped subscription narrowed to
the events a catalog is built from: `AgentSessionCreated`,
`AgentSessionForked`, `AgentSessionRenamed`, `AgentSessionGoalChanged`,
`AgentSessionTitleSourceChanged`, `AgentSessionStateChanged`,
`AgentSessionArchived`, `AgentSessionRestored`, and the project records a
delegated child changes (`ProjectAgentCreated`, `ProjectAgentUpdated`,
`ProjectTaskUpdated`, `ProjectChildWorktreeUpdated`). Run content, filesystem
changes, terminal and task traffic, collaboration entries, and workspace rename
and configuration events are left out. It requires the same
`SubscribeWorkspaceEvents` capability and uses the same workspace sequence, so
one client can follow both feeds with one cursor.

The answer is `WorkspaceSessionEvents`. Its `latest_sequence` is the workspace
feed head, so a client that received no event still advances past the ones this
subscription filters out, and `next_after_sequence` names the next page when the
answer was bounded to one response frame. `sessions` carries the workspace
session catalog whenever the client cannot be brought up to date from events
alone: on a first read, after the backend's stream epoch changed, and when
retention carried the cursor's window away. Such a resynchronizing answer carries
no events, because the catalog already is the state those events would have
built; a client rebuilds its rows from it and resumes from `latest_sequence`. A
session deletion has no event of its own, so it reaches a client through that
catalog.

The server sends WebSocket ping heartbeats, applies a configured request
deadline, accepts cancellation frames for pending transport tasks, and uses a
bounded outbound queue. A full queue closes the connection rather than
unboundedly buffering output. Disconnecting a client never cancels the
backend's agent, process, terminal, or journal work: a run executes on a
backend-owned worker, not on the connection that started it.

## Example domain operations

These names are illustrative; the schema should use explicit request and
event types rather than a generic "run arbitrary method" envelope.

```text
CreateWorkspace / ListWorkspaces
CreateAgentSessionInWorkspace / ListWorkspaceSessions
AttachSessionRepository / DetachSessionRepository / ListSessionRepositories
StartSessionAgentRun
PauseAgentRun
ResumeAgentRun
InterruptAgentRun
ApproveAgentAction
RejectAgentAction
RetryAgentStep
ForkAgentSession
ListProviders
ListModels
SetSessionModel
GetSessionContext
GetSessionFilesystemSnapshot
ReadSessionFile
ApplySessionEdit
SubscribeSessionFilesystemEvents
OpenTerminal
WriteTerminalInput
ResizeTerminal
StartTask
CancelTask
GetRepositoryStatus
```

M2 adds typed session-filesystem and process requests rather than exposing
filesystem or process primitives directly:

```text
AttachSessionRepository / DetachSessionRepository / ListSessionRepositories
ListSessionSources (12.1): the first repository or folder of many sessions in
one answer, naming only the sessions the caller may read
GetProjectSnapshotsForSessions (12.2): the projects of many sessions in one
answer, one entry per project, naming only sessions the caller may read
PreflightProjectMigration / ExportProject / ImportProject (12.3): move a
project's stored state to another worker. The preflight lists work that refuses
the move and local Git state or mounted folders it would leave behind; export
and import move the serialized project in chunks, and the final import chunk
stores it in one transaction and reads it back against the exported digest.
Working files, grants, credentials and event cursors are not carried; each
moved session gets an empty filesystem on the target, and the final response
lists the repositories and folders to attach again
GetSessionFilesystemSnapshot / GetSessionFilesystemChanges
ReadSessionFile / ApplySessionFilesystemEdit / TakeSessionFilesystemControl
CreateSessionCheckpoint / RevertSessionCheckpoint / UndoSessionEdit
SetSessionApprovalPolicy
OpenSessionTerminal / WriteSessionTerminalInput / ResizeSessionTerminal
GetSessionTerminalEvents / CancelSessionTerminal
StartSessionTask / GetSessionTask / GetSessionTaskEvents / CancelSessionTask
```

Session filesystem edits carry an optional content revision and return a
structured conflict when it no longer matches. A session's filesystem change
history is polled with `GetSessionFilesystemChanges` and an `after_sequence`
cursor; the same changes also arrive as `SessionFilesystemChanged` events on
the session event stream (`crates/loom-protocol/src/requests.rs`,
`crates/loom-model/src/events.rs`). Terminal and task output is
delivered as bounded, sequence-numbered records; snapshots remain available
after a client disconnects. Policy evaluations are agent events before a
tool executes, and the existing approval request/decision events remain
authoritative for approval-required actions.

Agent and Edit modes allow read, write, command, and network actions without
prompting by default; the session settings can opt out, which restores explicit
approval for writes, commands, and network actions. **Auto approve** remains an
explicit mode. The default policy allows destructive actions; exactly two
built-in tools are classified as destructive, `github_push_branch` and
`github_remove_labels`, and a client that wants to gate them sets the
destructive dimension to `RequireApproval`, which prompts per instance. `Deny`
on that dimension stays available to a deployment that wants a hard refusal,
and `run_command` is a command action that stays runnable in automatic mode.

M3 adds typed provider and durable-orchestration requests:

```text
StartAgentRunWithOptions
PauseAgentRun / ResumeAgentRun
ForkAgentSession
RetryAgentFromCheckpoint
ListProviders / ListModels
DiscoverProviderModels
GetProviderHealth
ConfigureGitHubCopilot
ConfigureApiKeyProvider / RemoveApiKeyProvider
ConfigureOpenAiCompatibleProvider / RemoveProvider
StartGitHubCopilotLogin / GetGitHubCopilotLoginStatus
GetRunUsage
InspectAgentContext
```

`StartAgentRunWithOptions` carries `SessionLimits` and
`ContextAssemblyOptions`. Limits are reported in `RunLimitReached` and
`RunUsageUpdated` events; a context budget failure is a structured
`context_limit_exceeded` failure rather than silent truncation or provider
failover. A `UsageSnapshot` counts the chat model's tokens and, in a separate
`decider` bucket, the tokens Jev reported for the run's `decide` calls, so the
chat budgets measure the chat model only and a client shows the two figures
apart. Jev calls are bounded per run by the workspace setting
`jev.max_decide_calls_per_run` (default 50; `0` or absent means the default),
pinned in the run's Jev policy when the run starts; a call past it returns a
failed tool result
and is not sent. Jev tokens are not priced, so `cost_micros` excludes them; the
`decider` token counts are the spend record. A `decide` result stores the Jev
model name and usage for display and accounting, and the runtime strips both
from the copy the chat model reads. `ContextInspected` events identify required, included, omitted, and
compacted context items. Before each model call, the runtime clamps configured
windows to the active model's advertised limit, counts tool schemas once, and
sends the reserved output limit to the provider. Models without a known window
use a visible 8,192-token fallback unless a window is configured explicitly.

At 90% of the input budget, context assembly keeps recent exchanges together
and replaces older history with bounded, explicitly lossy excerpts. System and
repository instructions, the original task, and the latest user direction remain
intact. Large tool outputs may be shortened with omission markers; call IDs and
arguments are preserved. If required context or the latest exchange still cannot
fit, the run reports a context-limit error. Compaction uses the active provider's
token estimator; these counts remain estimates, not server-side token guarantees.

When a provider ends a turn because it reached the model's output-token limit
without requesting a tool, the runtime keeps the partial response and resumes
with a bounded continuation prompt instead of failing the run. If the model
keeps reaching the limit, the run fails with an explicit output-token error
after a small number of attempts.

The runtime persists the summary and its history boundary across recovery,
retaining the full transcript separately. The UI shows estimated input usage and
output reserve, and records compaction in the timeline. Excerpts preserve the
beginning and end of older content; they are not model-generated semantic
summaries and may omit intermediate decisions or details.

Provider summaries contain provider/model IDs, capabilities, credential
reference IDs, and health state, never raw credentials. Normalized provider
authentication, rate-limit, invalid-response, and unavailable errors retain
retryability without echoing response bodies or request headers.
`ProviderSummary.api_key_configurable` is optional and defaults to false so
new clients do not offer setup on older workers. `ConfigureApiKeyProvider`
accepts a provider ID and API key for a registered API-key provider and returns
only `ProviderConfigured`; the secret-bearing request is excluded from the
durable idempotency journal. The client requires WSS for remote workers
(loopback WS is allowed) before sending the key. `RemoveApiKeyProvider` takes
only the provider ID and returns `ProviderConfigured`; it drops the stored
secret and leaves the provider in the catalog so it can be configured again.

Provider configuration remains in each backend's SQLite database. Newly
entered API keys are stored in a sibling `<database-stem>.credentials.json`
file, with owner-only permissions on Unix. The provider config stores only a
random credential reference into that backend-specific file, so databases on
the same host do not discover or reuse each other's new keys. Existing
OpenAI-compatible configs that point into the legacy host credential file are
migrated lazily when their backend opens: the key is copied into that
backend's credential file and the SQLite config is updated. The old entry is
retained so another existing backend can migrate independently; existing
provider-specific credentials such as GitHub Copilot remain in their current
store.

`ConfigureGitHubCopilot` accepts a GitHub device-flow access token only over an
authenticated connection, stores it in the worker's credential store, and
returns no credential material. It requires the separate `ConfigureProviders`
capability; tokens are not included in workspace configuration or provider
summaries. Clients must use WSS for remote workers (loopback WS is allowed)
when sending the credential. Browser clients instead use
`StartGitHubCopilotLogin` and `GetGitHubCopilotLoginStatus`: the worker performs
the device-code exchange and stores the resulting credential itself, so no
OAuth access token is sent through or persisted by the browser.

A device flow is also how a person signs in (`Access/StartGitHubSignIn`, see
[multi-user sessions](#multi-user-sessions)). That sign-in is not provider
configuration: it asks only for `read:user`, uses the token to read the GitHub
account once, and never stores it. Worker-wide provider configuration, including
`ConfigureGitHubCopilot`, stays with operator connections, while a person's
`StartGitHubCopilotLogin` adds a version of their own credential. A provider
device login also asks for `read:user`, so when it completes on a connection
with no person the worker binds that account too: the provider sign-in doubles
as the worker sign-in for an operator token.

Important event families include `AgentMessageDelta`,
`AgentPlanProposed`, `ModelChanged`, `AgentStepStarted`,
`ToolCallRequested`, `ToolApprovalRequired`, `ToolCallStarted`,
`ToolOutputChunk`, `AgentStepCompleted`, `AgentNeedsInput`, `AgentRunUsage`,
`SessionFilesystemChanged`, and `AgentRunCompleted`. Events must identify the
session, run, step, tool call, and sequence number so a client can render
partial progress and recover a consistent view.

Agent activity history is additionally represented by additive
`ActivityRecorded` events. Each record has a stable activity ID, an
optional parent activity and step, status, timestamps, and elapsed duration.
Model activities identify only the model turn; they do not invent or expose
private model reasoning. Tool activities retain the observable call
arguments and result, with typed file, search, and command details inferred
from the existing tool schemas. Existing lifecycle and tool events remain
authoritative and are preserved for older clients.

M3 also journals `StepStarted`, `StepCompleted`, `ContextInspected`,
`RunUsageUpdated`, `RunLimitReached`, approval/policy events, and forked
session history. `ProviderError`, `ContextError`, and `RecoveryRequired`
events retain normalized failure reasons without secret material. The backend
persists these events before acknowledging the
mutating request when durable mode is enabled. On restart, unfinished
provider calls are not replayed implicitly: recoverable runtime state is
paused and the client explicitly resumes or retries from its workspace
checkpoint. If a referenced credential is unavailable, the run remains
inspectable in `paused` state and receives `RecoveryRequired`; resuming then
returns the normalized provider authentication error rather than switching
models.

M5 adds only the capability-gated projections required for the focused agent
client:

```text
ListWorkspaces / ListWorkspaceSessions / GetAgentSessionSnapshot
GetAgentRunSnapshot / GetSessionEvents
GetSessionFilesystemChanges / ReadSessionFile / GetSessionVcsDiff
ListSessionTasks / GetSessionTask / GetSessionTaskEvidence
```

Worker-node management adds workspace-scoped
`GetWorkspaceConfigForWorkspace` and `SetWorkspaceConfigForWorkspace`
requests. The persisted config contains a revision,
worker WebSocket URLs, a CPU pulse threshold for session-card node indicators
(default 5%), the parallel project-agent limit, the auto-archive-completed-agents
switch (default on), the automatic-project-titles switch (default on), and the
run queue timeout (default 30 minutes); credentials, workspace
files, and session state are not included. Connected peers receive the updated config when nodes join or
are removed. Sessions remain owned by the node that created them; config
distribution does not migrate sessions.
Provider settings are maintained independently by each worker. The client can
open provider settings for any connected worker, and signing in configures that
worker rather than the client host or other workers.

The UI aggregates sessions from connected nodes and offers a node choice when
creating a session on a multi-node setup, defaulting to the startup backend.
Session and run requests are sent to the recorded owner. If that node becomes
unavailable or is removed, the session remains pinned there and is never
silently moved to another backend.

`GetWorkerNodeStatus` takes `known_capabilities`, a digest of the capability
list the caller holds; the answer omits `capabilities` when it matches.

`GetWorkerNodeStatus` reports CPU utilization and RAM usage as integer
percentages when available. CPU utilization is sampled by the host system
monitor between status requests (rather than inferred from CPU count or load
average); the first sample and unsupported measurements are unavailable.
Memory usage is calculated from total memory minus the operating system's
available memory. Each backend instance uses a UUID node ID that remains
stable for that instance, and its display name includes the host name plus a
short ID suffix so separate backend processes on one host remain distinguishable.
Clients should render unavailable values as `n/a`.

`GetArchiveRetentionPolicy` is read-only and returns
`archive_retention_policy { retention_ms, force_discard_worktrees,
sub_agent_retention_ms }`. It requires the `read_worker_node_status`
capability. Both windows default to 7 days; `retention_ms` is `null` or zero
when general retention is disabled, and `sub_agent_retention_ms` is `null` or
zero when archived sub-agents are kept.

`SetArchiveRetentionPolicy { policy }` replaces that policy and answers with the
normalized policy that was stored, so the caller sees exactly what the worker
will apply from its next sweep. It is a retryable mutation and requires the
separate `configure_archive_retention` capability, so a client that may only
read the worker status cannot turn automatic deletion on. A zero or absent
`retention_ms` disables retention while `force_discard_worktrees` is kept as
sent. The policy is stored in durable state and survives a restart; changing it
takes effect at the next sweep, because a change does not start one, and it
requires durable storage, so an in-memory worker refuses the request with
`unsupported_capability`.

A worker resolves its retention policy at startup in one order: an explicit
`--archive-retention`/`LOOM_ARCHIVE_RETENTION` window (with
`--archive-retention-force-discard`/`LOOM_ARCHIVE_RETENTION_FORCE_DISCARD`) wins
over the persisted policy and is persisted in turn, otherwise the policy loaded
when the durable state was opened applies, otherwise the built-in 7 day policy
applies. The startup log names the source that won. Automatic deletion itself remains an
internal backend operation rather than a client request: a client reads or sets
the active policy and observes the resulting session removals.

Session-card indicators pulse smoothly only while CPU usage is above the
workspace-configured threshold. The online color changes to red only after
three consecutive 10-second status polls report both CPU and RAM above 90%;
either metric at or below 90%, unavailable metrics, or a failed poll resets
the severe-load streak.

The existing M1-M4 mutations remain the control surface:

```text
CreateAgentSession / RenameAgentSession / ArchiveAgentSession
RestoreAgentSession
SetAgentSessionTitleSource
DeleteAgentSession
StartAgentRun / SendAgentMessage / SetAgentRunModel
PauseAgentRun / ResumeAgentRun / InterruptAgentRun
ApproveAgentAction / RejectAgentAction / RetryAgentStep
```

A project is titled automatically. A project's row in the sidebar is rendered
from its root agent session's `name`, so the backend chooses that name from the
work: the `title` the agent passes to `propose_plan` (3-6 words, no paths and no
quotes), or a title derived from the run's goal when the run never proposes
one. The title is sanitised (no paths or URLs, at most six words and 48
characters, first letter upper-case) and is only replaced when it diverges
enough from the current name. Only a project root is titled; a delegated sub
agent keeps the name its manager gave it.

`AgentSessionSnapshot.title_source` says who chose the current name: `auto`
when the backend chose it, `manual` after a person renamed the session. A
manual rename pins the title, so automation stops for that project.
`SetAgentSessionTitleSource { session_id, source }` changes the source without
renaming, returning `agent_session(snapshot)`, and requires the same
`control_agent_session` capability and owner role as `RenameAgentSession`. A
rename reports its source in `AgentSessionRenamed { session_id, name, source }`
(absent in older payloads, which read as `auto`), and a source change is
journaled as `AgentSessionTitleSourceChanged { session_id, source }`, so a
client can render the state from the event stream. A workspace turns the
behaviour off with `auto_title_projects: false`; the default is on, so an
upgraded workspace titles new projects without an operator action.

`ArchiveAgentSession` interrupts a non-terminal run for the session before
archiving it, so clients do not need to issue a separate interrupt request.

`DeleteAgentSession { session_id, force }` deletes an archived session and
returns `agent_session_deleted { session_id }`. It is a retryable mutation and
requires the separate `delete_agent_session` capability. Only archived sessions
can be deleted. Deletion is terminal: a deleted session cannot be restored, and
a restore request for it is `not_found`. Deleting a project root deletes every
descendant session of that project in one operation, using the same project
snapshot and cascade order as archiving. The `force` flag allows discarding a
dirty or locked linked worktree that would otherwise refuse the deletion;
without it, such a project is refused, and the caller decides whether to force
it.

`GetProjectChildModels { session_id }` returns `project_child_models {
project_id, policy }` for the project any member session belongs to, under
`read_project` and the observer role. `SetProjectChildModels { session_id,
policy }` replaces the policy of the project whose root is `session_id` and
returns the stored, normalized policy in the same response. It is a retryable
mutation under `control_agent_session` and the owner role. `policy` is `{
default_model_id, by_kind }`: an optional model for any delegated child and a
map from kind of work (1 to 32 bytes of `a-z0-9_-`, at most 16) to model.
Every model must resolve to a configured provider with pricing, `current` is
refused, and a member that is not the root is refused, all before any state
changes; an empty policy makes children reuse their parent's model again. Both
need durable storage. The delegation tools resolve a child's model from the
agent's explicit `model_id`, then the child's `kind`, then the default, then
the delegating agent's model, and list the policy in their descriptions.

`RestoreAgentSession { session_id }` returns
`agent_session_restored(snapshot)` and journals
`AgentSessionRestored { session_id }`, mirrored as the
`ServerEvent::AgentSessionRestored { session_id }` event. It is a retryable
mutation that requires the `control_agent_session` capability and at least the
owner session role. Only an archived session can be restored: it returns to
`Idle` and keeps its transcript, checkpoints, files, and checkouts, so a new run
can start and the retention sweep no longer considers it. Restoring a project
root restores every descendant that was archived with it; if a recorded member
was deleted since, the request is refused, names the missing session ids, and
changes nothing. An individual archived descendant can be restored on its own,
and a session is restorable whenever its row still exists, not only before its
deletion deadline.

Session and run snapshots must be sufficient to render the active
conversation, plan, step state, tool calls, approvals, bounded output,
questions, errors, and final summary after reconnect. Review responses are
read-only, session-scoped, and bounded; diffs and task artifacts retain stable
references without exposing credentials or shell strings.

The protocol has no editor-buffer, editor-layout, or language-service
requests, and no VCS index or commit mutations. VCS status, diff, branch, and
conflict reads remain available. Those descoped surfaces would be reintroduced
with the milestone that needs them.
All M5 operations work through both `InProcessConnection` and the
authenticated WebSocket adapter after normal version and capability
negotiation.

## Run execution and control

`StartAgentRun` registers the run and returns its snapshot as soon as the run
is observable; the run itself proceeds on a backend worker. Clients follow
progress through the session event stream, which receives assistant deltas
while a model call is still open.

A session accepts a new run only while it is `idle`. A run that completed,
failed, was cancelled, or is waiting for approval leaves the session in that
state, so a later start in the same session is refused with `invalid_state`
rather than replacing or restarting the previous run. A headless client that
wants to start work therefore resolves an idle session or creates a new one;
`loom-cli run` does exactly that and reports the refusal instead of retrying
under another session name.

`PauseAgentRun` and `InterruptAgentRun` raise a control flag and cancel the
in-flight model stream rather than waiting for it, so they are answered while
a model call is open. Requests that need exclusive access to a busy run
(`ApproveAgentAction`, `SendAgentMessage`, `RetryAgentStep`, and the
checkpoint retry) return a retryable `conflict` instead of blocking.

`SetAgentRunModel { run_id, model }` continues an existing run with another
model from its next turn instead of starting a new run. An idle run switches
immediately, so its next message already uses the new model. A run with a turn
in flight accepts the switch and applies it at the turn boundary, because a
model call already streaming cannot change provider. The request returns the
run snapshot; a queued switch still reports the current model until it is
applied, and the run then journals `ModelChanged { run_id, model }`. Selecting
the model the run already uses is a no-op. A switch within one provider keeps
the credential version the run pinned, while a switch to another provider
resolves the session's current selection for that provider.

Run projections (`GetAgentRunSnapshot`, `GetRunUsage`, `InspectAgentContext`)
are served from the backend's cached run state. Run state, usage, pending
approval, and pending input are updated from events as they are journaled; the
message transcript in a projection is refreshed at each step boundary, so a
transcript may lag the event stream by one in-flight model call.

## Activity detail

Protocol 11.7 adds `activity_detail` to the requests that carry transcript
content: `GetSessionEvents`, `GetRecentSessionEvents`, `GetAgentRunSnapshot`,
`GetAgentRunTranscriptPage`, `GetAgentSessionSnapshot`,
`GetAgentSessionSnapshotMetadata`, and `GetAgentSessionInitialState`. It has
four values:

- `replies`: the agent's replies plus a blocking approval or input prompt, with
  no provider reasoning and no tool content.
- `activity`: replies and tool activity, without provider reasoning. Each
  argument string and successful result is cut to 256 bytes, a failed result to
  2 KiB.
- `reasoning` (12.0): `activity` plus provider reasoning.
- `full`: everything.

`GetAgentRunToolActivity { run_id, tool_call_id }` returns one call's activity
whole. `GetAgentSessionInitialState` carries the newest 64 activities of the
active run and sets `older_activities_before` when more exist;
`GetAgentRunActivityPage { run_id, before_timeline_ordinal, limit,
activity_detail }` pages the older ones.

The value is a projection, not a permission. A reduced level empties content
fields but never drops an event or message record, because sequence numbers,
message ordinals, page cursors, and client idempotency depend on the records
staying. Cursors, ordinals, and page boundaries are therefore identical at
every level, and a client can change levels without losing its place. A
blocking approval or input prompt keeps its tool arguments at every level,
because those arguments are the control the person answers. Run control state,
usage, the plan, and the run summary are likewise returned unchanged.

An omitted field means `full`.

A run emits `ContextInspected` for its first step, when the budget or the
compaction coverage changes, and when included or omitted tokens move by at
least 1% of the input budget. `InspectAgentContext` returns the latest
inspection.

A live `ContextInspected` event keeps its totals, budget, and compaction note at
every level, and its per-item breakdown only at `full`. A run journals one per
step and the breakdown grows with the conversation, while a live display renders
the totals; a reader that wants the breakdown asks `InspectAgentContext`, which
returns the whole inspection.

Changing the level re-reads the run: content the client did not fetch cannot be
shown later, so a level that renders more than the last read has to ask again.
Levels that need the same projection change only the display.

## Multi-user sessions

Protocol 11.3 adds identity, roles, and presence; 11.4 adds attributed chat
and ordered run actions. Provider credential selection uses the same 11.4
version. 11.5 adds access requests. 11.6 adds GitHub sign-in. 11.7 adds the
activity-detail projection. 11.8 adds provider API-key removal. 11.9 adds
resuming a remembered GitHub identity. 11.10 adds creating a sub project from
the project it branches out of. 11.11 adds automatic project titles,
`SetAgentSessionTitleSource`, and the title source a rename reports. 11.12 adds
the session goal field, request, response, and event; 11.13 adds clearing it.
11.14 adds the one-time sign-in credential; 11.15 adds `RestoreAgentSession`
with its response and `AgentSessionRestored` event; 11.16 adds `SetAgentRunModel`
and the `ModelChanged` run event; 11.17 adds `GetProjectChildModels` and
`SetProjectChildModels` with the `ProjectChildModels` response; 11.19 adds the
`mark_landed` project child control action, which records a reviewed result the
manager landed itself and reports `landed_by` on the worktree; 11.20 adds the
file scope a code delegation declared for its child's commit and the override
recorded when a commit outside it lands, both reported on the project child
worktree record; 11.21 adds the `rebase` project child control action and the
optional `onto` target it replays a finished child's own commits onto; 11.22
adds event subscriptions. 12.0 is the binary wire format and the payload
changes described under [wire format](#wire-format) and
[activity detail](#activity-detail). Within a major, every addition is a new
enum variant, a capability, or a field with a compatible default.

### Signing in with GitHub

An interactive client is not expected to hold a per-person bearer token. GitHub
sign-in is enabled on a worker unless the operator switches it off
(`loom-server --no-github-sign-in`), and `--allow-github-login <login>`
(repeatable) narrows who may sign in; with no allowlist any GitHub account may.
A WebSocket upgrade that carries **no** credential at all is accepted and the
connection starts *pre-login*: it has no participant identity and no session
grants. A pre-login connection may only:

- `Negotiate` and `DiscoverCapabilities` (capability `git_hub_sign_in`);
- `GetWorkerNodeStatus`, so a client can show which worker it reached;
- `Access/GetCurrentParticipant`, which reports `participant: null`;
- `Access/StartGitHubSignIn`, `Access/GetGitHubSignInStatus`, and
  `Access/SignOutGitHub`.

Every other request fails with `authentication_required`. When sign-in is
disabled (`--no-github-sign-in`), or when a credential is presented, the
upgrade behaves exactly as before: an operator bearer token is required. The
listener bounds how many connections may wait to sign in at once, releases that
slot once a person is bound, and closes a connection that is still unsigned
after its sign-in window.

A sign-in is a GitHub device flow:

1. `StartGitHubSignIn` → `GitHubSignInStarted { login_id, user_code,
   verification_uri, expires_in, interval }`. The client shows the user code and
   verification URI. The worker asks GitHub only for the `read:user` scope and
   never stores the resulting GitHub token as a provider credential.
2. The client polls `GetGitHubSignInStatus { login_id }` →
   `GitHubSignInStatus { status }`, where `status` is `pending`,
   `signed_in { participant }`, or `failed { message }`. The person's identity is
   derived from the immutable numeric GitHub account id, so it survives a login
   rename and a second sign-in; the display name is the GitHub login. Only the
   connection that started a sign-in reads it.
3. `signed_in` means this connection is now bound to a person. If the GitHub
   login is not on the worker's allowlist, the sign-in fails and the connection
   stays pre-login.
4. `SignOutGitHub` → `SignedOutGitHub` ends the binding: the person's presence
   is dropped from every roster they appear in, and a connection that was
   accepted without a credential returns to the pre-login state.
5. A client remembers the participant id per worker, keyed by a durable worker
   identity — the address a worker is reached at, or a local worker's state
   database — and never by `WorkerNodeStatus::node_id`, which names one
   worker process and is regenerated whenever that process starts. A later
   connection with an unrestricted operator token may send
   `ResumeGitHubIdentity { participant_id }` → `GitHubIdentityResumed {
   participant }`, which binds presence again without a new device flow. The
   worker resumes only a person already in its directory and only on an operator
   token; a connection accepted without a credential still has to sign in.

The poll that first reports `signed_in` may also carry `resume_token`, the
person's own revocable credential. The client stores it and presents it as the
bearer credential on a later connection; the worker then binds that connection
to the same person, subject to the session roles that person holds. It is not
an operator token: it reaches only what that person is granted. The worker
keeps only the credential's digest, and a sign-out revokes it. An older worker
sends no field at all, so a client treats it as optional.

Anyone with a GitHub account *may* complete the device flow, but a signed-in
person holds no session grants until an owner grants one (see access requests).
An operator bearer token stays what it was: an unrestricted, unbound client for
headless use. It may sign in too, and is then both an operator and a person.

### Identity and roles

The worker binds a participant identity to a connection; no request names its
own author. A participant id derived from a GitHub account id is stable across
renames and re-authentication, and an operator token is not bound to a person
and is governed by token scope only.

Each session grants every person one role:

| Role | Allowed |
| --- | --- |
| `observer` | Read the session, its runs, roster, revisions, and credential metadata. |
| `participant` | Everything an observer can, plus peer chat, agent direction and answers, approve/reject, pause/resume/interrupt/retry, terminals, tasks, and edits. |
| `owner` | Everything a participant can, plus grants and roles, credential selection, repository search and attach/detach, rename, archive, delete, and approval policy. |

`ClientRequest::required_session_role` returns the least role a request needs.
New grants start as `observer`. The session creator is its owner. The last
owner cannot be demoted or revoked. Revocation fails the person's later
requests and closes their WebSocket connections with close code 1008.

A sign-in on a connection that also holds an unrestricted operator token — a
scope that names neither a workspace nor a session — makes the signed-in person
the `owner` of every session that has no owner, and that is persisted before the
sign-in is reported as `signed_in`. The token already reaches every session, so
the ownership follows it rather than granting more. Everything else is
unchanged: a session with any grant is left untouched, because its last owner
can be neither demoted nor revoked; a pre-login connection holds no token and
adopts nothing; and a token restricted to named workspaces or sessions adopts
nothing either. Role enforcement is unchanged — the sign-in adds grants, it does
not bypass a check.

### Access requests

`ClientRequest::Access(AccessRequest)`:

- `GetCurrentParticipant` → `CurrentParticipant { participant }` (`None` for
  an operator connection).
- `ListParticipants` → `Participants`.
- `GetSessionRoster { session_id }` → `SessionRoster { entries }`. One
  `RosterEntry` per person: identity, role, presence (`online`, `away`,
  `offline`), connection count, last activity. A connection silent for 45 s is
  stale; a live person idle for 5 min is away.
- `GrantSessionAccess`, `SetSessionRole` → `SessionGrant`;
  `RevokeSessionAccess` → `SessionAccessRevoked`. Owner only.
- `ListProviderCredentials` → `ProviderCredentials`: the caller's own
  credentials plus the worker default. Metadata only (provider, owner label,
  version, revoked); secrets never leave the worker.
- `SelectSessionCredential { session_id, credential_id }` →
  `SessionCredential`. Owner only. Applies to later runs.
- `GetSessionCredential { session_id }` → `SessionCredential { selection,
  credential }`; both `None` means the worker default.
- `GetRunCredential { run_id }` → `RunCredential { pin }`. Each run pins
  credential id, version, provider, and model when it starts; `pin` is `None`
  for runs started before pinning.
- `RevokeProviderCredential { credential_id }` →
  `ProviderCredentialRevoked`. Runs pinned to it fail their next provider call.

- `RequestSessionAccess { session_id, requested_role, note }` →
  `SessionAccessRequestPending(SessionAccessRequest)`. Needs only a
  participant-bound connection (capability `RequestSessionAccess`); no grant
  is required. One pending request per person and session: asking again
  replaces role and note and keeps the id. A note is at most 1 KiB. Asking for
  a role you already hold (or lower) fails with `invalid_request`.
- `ListSessionAccessRequests { session_id }` → `SessionAccessRequests`.
  Owner only. Oldest first.
- `ApproveSessionAccessRequest { session_id, request_id, role }` →
  `SessionAccessRequestResolved { request, decision, grant }`. Owner only.
  Grants `role`, or the requested role when `role` is `None`.
- `DenySessionAccessRequest { session_id, request_id, reason }` →
  `SessionAccessRequestResolved`. Owner only. Access is unchanged.
- `WithdrawSessionAccessRequest { session_id, request_id }` →
  `SessionAccessRequestResolved` with `decision: withdrawn`. Only the
  requester; anyone else gets `not_found`.

Pending requests persist (table `session_access_requests`, schema v11) and are
removed when decided or withdrawn.

The same `Access` domain carries the GitHub sign-in requests described under
[signing in with GitHub](#signing-in-with-github): `StartGitHubSignIn`,
`GetGitHubSignInStatus { login_id }`, `SignOutGitHub`, and
`ResumeGitHubIdentity { participant_id }`. They need no session and no grant;
resuming additionally needs an unrestricted operator token.

A missing, revoked, or mismatched credential fails with
`provider_authentication` and a recovery hint (the owner signs in again or
selects another credential). There is no fallback to another account.

`RepositoryRequest::SearchGitHubRepositories` takes an optional `session_id`.
A participant-bound connection must name a session it owns; operator
connections may omit it.

### Collaboration requests

`ClientRequest::Collaboration(CollaborationRequest)`:

- `SendPeerMessage { session_id, text }` → `PeerMessageSent { entry }`. Peer
  chat is stored in the session history, is never added to model context, and
  never starts or continues a run. The protocol has no per-person delivery:
  every peer message goes to the session's people. Clients pick the recipient
  from a leading mention, so no modal state can misroute a message: `@agent`
  sends the rest of the text to the agent, `@people` sends peer chat, and
  `@<name>` sends peer chat addressed to the roster person whose name matches.
  Any other leading `@` word is a file reference and leaves the text on the
  agent path.
- `DirectAgent { run_id, expected, text }`,
  `AnswerAgentQuestion { run_id, expected, text }`, and
  `ControlRun { run_id, expected, action }` → `RunAction(RunActionOutcome)`.
- `DiscardQueuedDirections { run_id }` → `QueuedDirectionsDiscarded { run_id,
  count }` (12.4). A direction sent to a run that is working waits in a durable
  queue for the agent's next safe step; this withdraws every one the agent has
  not read, and `count` is how many there were. A running run drops them at its
  next boundary before delivering, an idle one at once, and the cursor is
  stored so a restart does not bring them back. It needs no `expected`
  revision, because it changes nothing the run has acted on. Participant role.
  An `Interrupt` also discards what is still queued, so a message sent with it
  is the only instruction the agent gets. A worker older than 12.4 refuses the
  request as unsupported.
- `GetRunRevision { run_id }` → `RunRevision { revision }`. Observer role.
- `ListSessionCollaboration { session_id, after_sequence, limit }` →
  `SessionCollaboration { entries, next_after_sequence }`. Observer role. The
  retained `CollaborationEntry` records of the session, oldest first, each
  with its feed sequence; at most 500 per page. Clients read it on session
  load and reconnect to rebuild peer chat and attribution, and de-duplicate
  it against live `Collaboration` events.

Sends need the participant role. Text is limited to 16 KiB.

### Fleet Mesh requests (13.0)

Protocol 13.0 introduces the replicated **Fleet Mesh** (`ClientRequest::Fleet(FleetRequest)` → `ServerResponse::Fleet(FleetResponse)`) and removes `WorkspaceConfig.worker_nodes` and legacy `?token=` pairing links (breaking change; see [fleet-mesh-design.md](fleet-mesh-design.md)):

- `GetFleetState { since_clock }` → `FleetState { state, vault_summaries, local_worker_id }`. Requires `ReadFleet`. Returns the signed `FleetState` with the encrypted `vault` omitted for client connections.
- `CreateWorkerEnrollment { ttl_secs, label }` → `WorkerEnrollment { enroll_code, expires_at, sponsor_urls }`. Requires `ManageFleet` and operator/admin authority. Mints a single-use `loom_join_...` code.
- `JoinFleet { enroll_code, worker_id, name, endpoints, signing_pubkey, encryption_pubkey }` → `FleetJoined { state }`. Available on a pre-login connection only while an active enrollment exists. Verifies and atomically consumes the single-use join code, signs the joining worker into `FleetState.workers`, wraps all active `FleetVault` DEKs (and the fleet Ed25519 signing key) for the new worker's `X25519` public key, and returns the full signed `FleetState`.
- `RetireWorker { worker_id }` → `WorkerRetired { state, shared_secret_labels }`. Requires `ManageFleet`. Tombstones the worker, re-keys every active `FleetVault` secret without it, and lists external secret labels the operator should rotate if the retired host was lost or compromised.
- `CreateDeviceEnrollment { ttl_secs, role }` → `DeviceEnrollment { enroll_code, expires_at, seed_urls }`. Requires `ManageFleet`. Mints a single-use `loom_pair_...` code carried strictly in a `#join=<seeds>&enroll=loom_pair_...` URL fragment.
- `RedeemDeviceEnrollment { enroll_code, device_name }` → `DeviceEnrolled { fleet_id, device_id, device_token, state }`. Pre-login. Exchanges the single-use code for a per-device `loom_dev_...` token valid across every worker in the fleet.
- `ListDevices` → `Devices { devices }` (`ReadFleet`) and `RevokeDevice { device_id }` → `DeviceRevoked { device_id }` (`ManageFleet`). Revocations gossip to all workers via `SyncFleetState`.
- `UpdateFleetDefaults { defaults }` / `SetWorkerOverrides { worker_id, overrides }` → `FleetState`. Updates replicated defaults or per-worker overrides (`ManageFleet`).
- `SyncFleetState { state }` → `FleetState`. Merges an incoming signed `FleetState` via deterministic CRDT convergence (verifying Ed25519 signatures and tombstone dominance).
- `RotateFleetKeys` → `FleetKeysRotated { new_fleet_signing_pubkey }` (`ManageFleet`).
- `WorkspaceEvent::FleetStateUpdated { state_clock }` notifies subscribers when the local worker's replicated fleet state advances.

### Ordering and conflicts

`RunRevision` is `{ attempt_id, control_revision, action_sequence }`. The
server serializes every direction, answer, and control action on a run. An
action is applied only if its `expected` revision equals the current one; it
then advances `action_sequence` and answers `Accepted { entry, revision, run }`.
Otherwise it answers `Conflict { expected, current, run }` and changes
nothing. `action_sequence` is persisted per run (table
`run_action_sequences`, schema v11) with every state save, so it survives a
backend restart and a revision issued before the restart never matches a
different state after it. Two people acting on the same revision get one acceptance and one
conflict, in the order the server received them.

Clients send the revision they decided against (from `GetRunRevision`, the
last outcome, or the last `Collaboration` event). On `Conflict` a client
should keep the user's draft, adopt `current`, show the new run state, and let
the user decide again. Legacy `RunRequest` variants pass through the same gate
without a revision check, so they are ordered and attributed too.

A headless supervisor re-reads `GetRunRevision` and retries once after a
`Conflict` for `DirectAgent`, `AnswerAgentQuestion`, and the Approve/Reject
control actions, because those intents are idempotent. It does not retry
`Interrupt` by default: a stale revision must not stop a run whose state the
caller has not seen, so `loom-cli stop` reports the `conflict` code and changes
nothing unless the caller opts in. `loom-cli wait` and `loom-cli status` derive
their report from `GetAgentSessionSnapshotMetadata`; a run parked on an
approval or a question is reported as blocked with exit `3` instead of waiting
for a person. `loom-cli liveness` reads the same metadata and treats an
archived or terminal session as `dead`, an unknown id as `gone`, and a
transport failure as `unknown`, so it never mistakes an unreachable worker for
a missing session.

### Events

- `ServerEvent::Collaboration { entry }`: a `CollaborationEntry` with
  `author` (`participant` with identity and role, or `operator`), `recipient`
  (`agent` or `people`), `kind` (`peer_message`, `agent_direction`,
  `agent_answer`, `run_control`, `access_changed`, `access_request_decided`),
  optional `run_id` and `revision`, and `created_at`. Persisted in the session
  history. Grants, role changes, revokes, and approve/deny decisions are all
  recorded here with their author.
- `ServerEvent::SessionRosterChanged { entries }`: the full roster after a
  connect, disconnect, grant, role change, or revoke. Clients replace their
  copy. Presence is live state, not history: only the latest roster per
  session is kept, outside the retained window, and it is never written to
  the durable feed, so presence churn never evicts history events. After a
  restart or for the current state, read `GetSessionRoster`.
- `ServerEvent::SessionAccessRequested { request }`: a request was filed or
  replaced. Delivered to the session's owners and the requester only.
- `ServerEvent::SessionAccessRequestResolved { request, decision }`: a
  request was approved, denied, or withdrawn. Delivered to the owners and the
  requester (the requester sees it on the cross-session stream even before
  holding a grant).

## Event subscriptions

A WebSocket listener accepts a `subscribe` client frame
carrying an ordinary request envelope for `GetSessionEvents` (with a
`session_id`) or `GetWorkspaceSessionEvents`. It answers immediately, then
again under the same `request_id` whenever the same read has something new,
advancing the cursor itself. Reads are authorized and filtered exactly as
requests are, at most four times a second per session subscription and once a
second per workspace subscription. An error or a resynchronizing snapshot ends
the subscription, as does a `cancel` frame for the `request_id`. A connection
holds at most 8 subscriptions, counted apart from requests in flight.

The browser client subscribes; the native clients poll.

## Headless polling client

`loom-cli` reads the journal with one pull loop; this slice adds no push
subscription. It sends `GetSessionEvents` with `after_sequence` and never waits
for unsolicited server events.

- **Polling.** The interval starts at 250 ms and doubles per empty poll to a
  2000 ms ceiling; the first response that carries an event resets it to 250 ms.
- **Paging.** While a response names `next_after_sequence`, the client requests
  the next page at once with that cursor, so one logical batch is not split
  across polls. A response that names no continuation has reached the latest
  journaled event.
- **Snapshot replaces the cursor.** A `SessionEventsSnapshot` answer means the
  requested cursor is no longer retained. The client replaces its local
  projection state and renders only events newer than the highest sequence it
  has already rendered. A snapshot cannot page: it carries a window bounded to
  its newest events, and `oldest_sequence` names the first sequence the response
  actually carries. Events between the cursor and that window are not in the
  response and cannot be requested again through this verb, so the client
  reports them as a gap, resumes from `latest_sequence`, and never reprints an
  event it already emitted.
- **Gap reporting.** When a truncated snapshot leaves a range the client cannot
  obtain, `loom-cli` prints `warning gap <first>..<last>: <n> event(s) ...` on
  stderr and adds `gap { after, before, missing }` to its `--json` envelope,
  then resumes at the head of the window. A fresh read with no cursor has no
  gap: starting from the current window is its documented behaviour.
- **Epoch.** `stream_epoch` names one backend instance. A response that reports
  a different epoch invalidates the cursor: the client discards it and treats
  that same response as a snapshot, because the old sequence numbers no longer
  name the same events.
- **Cursor persistence.** An optional local cursor file records the URL, the
  session, the last rendered sequence, and the epoch. It is written atomically,
  through a temporary file plus a rename, after each rendered batch. The cursor
  file is client-local; the backend stores no per-client cursor.
- **Read-only verbs.** `ls`, `get`, `events`, and `peek` issue no mutation, so a
  read-only-scoped token can run them.
- **Control verbs.** `send`, `answer`, `approve`, `deny`, and `stop` send
  `GetRunRevision` and then one revision-guarded `Collaboration` request.
  `wait` polls `GetAgentSessionSnapshotMetadata` under a bound and reads the
  revision once it has a state to report; `status` and `liveness` read the
  metadata; `result` reads the session repositories, VCS status and diff, and
  the named task's evidence.
- **One run start id.** `run --new` with `--request-id <base>` derives the
  session creation and input attachment ids from `<base>` and uses `<base>`
  itself for the run start, because the idempotency cache is keyed by
  `RequestId` alone. One id for both mutations would replay the first
  response.
- **Anchoring.** The durable journal and `RequestId` idempotency remain the only
  authorities for resume and retries. `loom-cli run` starts a run and returns its
  ids without waiting, so waiting for completion stays a client concern.

## Reconnect and consistency

The backend event stream is authoritative. A client connection should:

1. Authenticate and negotiate protocol/capability versions.
2. Subscribe to one or more session streams from a known sequence.
3. Apply a snapshot when its sequence is no longer retained.
4. Resume event delivery without duplicating mutations.
5. Reconcile pending approvals and client commands after reconnect.

Long-running model calls, tool calls, processes, and child agents must not
depend on a frontend connection. A frontend can disconnect, reconnect from a
different device, and continue controlling the same backend session.

A session's events are journaled by whoever acts on it, so a client of a
worker that more than one person can reach follows the open session's stream
whether or not it has a run of its own: another person's run arrives there and
nowhere else. That follow poll may be slower than the poll of a run this
client started, because nothing is streaming yet, but it keeps running while a
shared session is open.
