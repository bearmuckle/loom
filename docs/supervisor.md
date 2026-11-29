# Built-in Supervisor

Loom ships a built-in, configurable supervisor that watches active sessions
in-process inside `loom-server` and acts strictly as an ordinary protocol
client.

## Architecture

- **Pure decision engine (`loom-supervisor`)**: No IO, network, database, or
  server dependencies (`cargo tree -p loom-supervisor` contains neither
  `loom-server` nor `loom-persistence`).
  - Versioned `SupervisorPolicy` (currently `schema_version = 1`) scoped per
    workspace or per project (`SupervisorScope::Workspace` /
    `SupervisorScope::Project`). Per-session policies and repository config
    files are intentionally out of scope.
  - Pure `decide(&SupervisorPolicy, &Observation, now) -> Vec<Action>`
    returning a closed `Action` enum (`Approve`, `Reject`, `Answer`, `Direct`,
    `Notify`, `ApplyModel`, `ProposeArchive`, `ProposeModel`, `ProposeReview`).
  - **Compile-time safety invariant**: `Action` deliberately has no `Merge` or
    `Archive` variant that runs without user confirmation. Archiving and
    multi-model review can only ever be *proposed* (`ProposeArchive`,
    `ProposeReview`) and require explicit user resolution through
    `ResolveProposal`. Applying a human-configured model preference when no
    explicit model was named is allowed via `ApplyModel`; when no configured
    candidate is available or direct application is unsafe (for example, an
    idle session with no run yet), model changes still go through
    `ProposeModel`.
  - Pure `model_family(model_id)` helper deriving a deterministic lowercase
    family slug (e.g. `claude`, `gpt`, `gemini`, `deepseek`) from both raw
    `provider/model` strings and `loom:model:v1:` encoded `ModelId`s, prepared
    for the upcoming multi-model review slice so two reviewers are not chosen
    from the same family.
- **Bot principal & protocol boundary**:
  - The supervisor driver runs in-process inside `loom-server` holding an
    ordinary `InProcessConnection` authenticated as `Principal::SupervisorBot`
    with a narrow capability set (`supervisor_bot_capabilities()`).
  - The bot is denied `ArchiveAgentSession`, `DeleteAgentSession`,
    `SetAgentRunModel`, `IntegrateProjectChild`, `SetPolicy`, `AllowExtraTool`,
    `RemoveExtraTool`, `AllowExtraCommand`, `RemoveExtraCommand`,
    `SetModelPreference`, `UnsetModelPreference`, `ResolveProposal`, worker
    credential administration, and all `SessionRole::Owner` requests with
    `ErrorCode::AuthorizationDenied`. Direct model application stays on the
    delegated child-spawn path and human/operator acceptance of `ProposeModel`.
  - Every action goes through normal dispatch, capability checks, revision
    checks (`RunRevision`), and durable idempotency. If a human acts first, the
    bot receives `Conflict` and backs off without retrying.
  - Request IDs are deterministically derived from `(policy_version, run_id,
    tool_call_id, action)` so server restarts never execute duplicate actions.
- **Storage & decision log**:
  - One new SQLite table `supervisor_policies(scope_kind, scope_id, version,
    policy_json, updated_at)` with optimistic concurrency (`expected_version`).
  - Every decision is persisted as a typed `WorkspaceEvent::SupervisorDecision`
    in the existing workspace event journal. Proposal resolutions are recorded
    as `WorkspaceEvent::SupervisorProposalResolved`.
  - The "overview on return" is computed on demand by querying `ListDecisions`
    when the user returns (no scheduled job and no extra state).

## Defaults and Behaviours (Slice 1)

When **no policy is saved** for a workspace or project, the supervisor is
dormant and sends **0 protocol requests**.

When a policy is saved with `SupervisorPolicy::default()`:

| Behaviour | Default | Notes |
|---|---|---|
| `afk.enabled` | `false` | Off by default. |
| `afk.read_only_auto_approve` | `true` | Only active when `afk.enabled = true`. Evaluates built-in read-only tools plus `afk.extra_read_only_tools`, and for `run_command` evaluates `loom_core::ReadOnlyCommandPolicy` first (`git` read subcommands, `ls`, `cat`, `head`, `tail`, `wc`, `rg`, `grep`, `file`, `stat`, `pwd`, `tree`, `du`) and then `afk.extra_read_only_commands` under conservative argument rules. Validates `cwd` as a scoped relative path and fails closed on unknown `run_command` fields, `claude_code_permission`, and arbitrary shell text. |
| `afk.question_strategy` | `escalate` | `escalate` leaves questions for the user; `simplest` answers using deterministic built-in rules only (no model calls in slice 1). |
| `afk.deny_after_secs` | `300` | Rejects non-read-only approvals after this delay with `afk.carry_on_message`. |
| `afk.carry_on_message` | `"User is away; skip this change for now and carry on with read-only work or other tasks."` | Editable from CLI (`--carry-on-message`), Settings -> Supervisor, and bot-mode quick settings (1 to 2048 bytes). |
| `afk.extra_read_only_tools` | `[]` | Up to 64 extra non-shell read-only tool names. Rejects `FORBIDDEN_BLANKET_READ_ONLY_TOOLS` (including `run_command`, `claude_code_permission`, file mutators, shells, GitHub/project mutators). Never allows `run_command`. |
| `afk.extra_read_only_commands` | `[]` | Up to 64 bare program names (`^[A-Za-z0-9][A-Za-z0-9._+-]*$`, no path separators) consulted **only** when `ReadOnlyCommandPolicy` does not accept a `run_command`. Rejects `FORBIDDEN_EXTRA_COMMANDS` (shells/wrappers, interpreters/runtimes/build tools, filesystem/process mutators, network/write-capable and positional-subcommand mutators) and rejects built-in programs (including `git`, stripping trailing `.exe`/`.cmd`/`.bat` and version suffixes via the shared `loom_core::command_matches_stem` helper) so extras can never widen `git` or other built-in allowlists. Extra commands only permit `-h`, `--help`, `--version`, and `-V` as dash-options (rejecting `-v`, `-c`, `-e`, `-f`, `--exec`, `--eval`, `-o`, `--output`, etc.) plus non-option operands free of shell metacharacters, `..`, and absolute/drive paths. |
| `hung_watch.enabled` | `true` | Advisory only. Emits one `HungToolCall` notice per tool call past `hung_watch.threshold_secs` (default `300` s). |
| `usage_guard.enabled` | `true` | Advisory only. Evaluated for both workspace-level policies and active project-scoped policies (respecting project overrides of `warn_at_pct`, default `80`%). Emits one `UsageWarning` notice per threshold crossing per provider window. |
| `model_preferences` | `{}` | Additive v1 map of up to 16 free-text task kinds (normalized via `normalize_child_model_kind`: 1..=32 bytes, `a-z0-9_-`, starts with alphanumeric; e.g. `plan`, `build`, `review`, `cheap`, or `default`) to `{ model, thinking?, fallbacks }`. Model IDs are stored in canonical `loom:model:v1:["<provider>","<model>"]` form (CLI accepts `provider/model` or encoded IDs; rejects empty IDs and `current`). `thinking` (`loom_core::ThinkingLevel`) accepts `off`, `low`, `medium`, `high`, or `max` and travels on the wire as an optional sibling field on `StartSessionAgentRun`, `StartSessionAgentRunWithOptions`, and `SetAgentRunModel` into `CompletionOptions::thinking`. Up to 8 ordered fallbacks per kind. |

### Model Preferences: Apply-or-Propose, Thinking on the Wire, and Accept Semantics

Supervisor `model_preferences` layer alongside (without replacing) per-project `ProjectChildModelPolicy`:

- **Thinking level on the wire & providers**:
  - `StartSessionAgentRun`, `StartSessionAgentRunWithOptions`, and `SetAgentRunModel` carry an optional `thinking: Option<ThinkingLevel>` (`off` | `low` | `medium` | `high` | `max`) alongside `model` (additive, `#[serde(default, skip_serializing_if = "Option::is_none")]`, so older clients and snapshots keep working without breaking `ModelId` encoding).
  - The run persists `thinking` on `AgentRunSnapshot` / `AgentTask` and forwards it through `CompletionOptions::thinking` on every `ModelRequest`.
  - OpenAI Chat Completions (`OpenAiCompatibleProvider`, `OllamaProvider`, OpenAI/DeepSeek/Copilot chat completions) emit `"reasoning_effort"` (`off` → `"none"`, `low` → `"low"`, `medium` → `"medium"`, `high` → `"high"`, `max` → `"max"`), and OpenAI Responses API (`responses_request_payload`) emits `"reasoning": { "effort": ... }` (compatible gateways that only accept `none`/`low`/`medium`/`high` may reject `"max"`).
  - `ClaudeCodeProvider` maps `thinking` to the Claude Code CLI `--effort` flag (`low` → `--effort low`, `medium` → `--effort medium`, `high` → `--effort high`, `max` → `--effort max`), omitting `--effort` when `thinking` is `None` or `off` (Claude Code has no portable `"off"`/`"none"` effort flag; older Claude Code binaries that predate `--effort` may reject the flag when a level is requested).
  - `DeterministicProvider` records the last observed `thinking` level (`last_thinking`) and echoes a short reasoning delta when `Some`, without altering the demo script's tool-call sequence or cursor behaviour.
- **Delegated child spawn** (resolve order): explicit model → project `ProjectChildModelPolicy` kind/default → supervisor project `model_preferences` (kind, then `"default"`) → supervisor workspace `model_preferences` (kind, then `"default"`) → parent model.
  - When a preference hits and the preferred model (or first available fallback) is live on the worker, it is applied directly at spawn and journaled as `Action::ApplyModel` (`Applied`). Any configured `thinking` level on that preference is persisted on `DelegatedTaskRecord` and forwarded into the child run's `StartRunInput.thinking`; delegated tasks without a configured thinking level start with `thinking: None`.
  - When neither the preferred model nor any fallback is available, the child falls back to the parent model and the supervisor journals `Action::ProposeModel` (`Recorded`) instead of silently ignoring the preference.
  - Explicit models named by the caller are **never** overridden.
- **Idle sessions (no run yet)**: `CreateAgentSessionInWorkspace` has no model field. When a `"default"` preference is configured and a session is `Idle` with no run yet, the supervisor driver emits `Action::ProposeModel` (including `thinking` if configured) once per `(session, policy_version)` instead of overriding a user-selected run model.
- **Resolving `ProposeModel` and optional `model` on run start**:
  - `--accept` on a session with an active or latest applicable run authorizes and executes `RunRequest::SetAgentRunModel` (including `thinking`), switching the run's model and returning `SupervisorProposalResolutionOutcome::Applied`.
  - `--accept` on a session with no run yet persists the proposed model (and `thinking`, if set) on the session as `intended_model` / `intended_thinking` (additive session fields + `SessionEvent::AgentSessionIntendedModelChanged`), records acceptance in the journal, and returns `SupervisorProposalResolutionOutcome::RecordedNoActiveRun`.
  - `StartSessionAgentRun` and `StartSessionAgentRunWithOptions` accept an optional `model` (`#[serde(default)]`). An explicit non-empty client `model` always wins (preserving full backward compatibility for older clients that always send `model`). When `model` is omitted or empty, the server consumes the session's stored `intended_model` (and `intended_thinking` when the request's `thinking` is omitted); if both are absent, the request fails with `ErrorCode::InvalidRequest`. Once a run starts (whether using the stored model or overriding it with an explicit model), the session's `intended_model` and `intended_thinking` are cleared so stale proposals never leak into later runs.
  - Client adoption: `loom-ui` has standalone model and thinking-effort pickers in the composer (`session-model-select` and `composer-thinking`). It adopts `intended_model` and `intended_thinking` eagerly on an accepted `ProposeModel` (`ProposalResolved`, including `RecordedNoActiveRun` and `Applied`), on `AgentSessionIntendedModelChanged`, and on idle session snapshot loads. Starting a run omits `model`/`thinking` only while *both* pickers still match the pending `intended_model`/`intended_thinking`; changing either picker sends explicit `model` and `thinking` so the user's choice wins. `loom-cli run` without `--model` omits `model`/`thinking` on `StartSessionAgentRunWithOptions` when reusing an existing session with a pending `intended_model`, falling back to the first credentialed provider default only when no `intended_model` is stored (`--model` always overrides).
  - `--reject` is journal-only (`SupervisorProposalResolutionOutcome::Rejected`).
  - `ProposeReview` remains deferred (journal-only, `SupervisorProposalResolutionOutcome::Deferred`).

## Protocol & Authorization

- Capabilities: `ConfigureSupervisor`, `ReadSupervisorDecisions`.
- Requests (`ClientRequest::Supervisor`):
  - `GetPolicy { scope }`: operator (or supervisor bot) for `Workspace` scope; at least `SessionRole::Observer` (observers, participants, and owners who can read the project, plus operators and supervisor bot) for `Project` scope. Returns the policy plus a read-only `catalog` (`SupervisorAllowlistCatalog`: built-in read-only tools, built-in safe-shell programs, forbidden tools, forbidden extra commands) derived directly from the classifier's constants.
  - `SetPolicy { scope, expected_version, policy }`: `Conflict` on stale version; operator only for `Workspace` scope, `SessionRole::Owner` for `Project` scope; denied for `Principal::SupervisorBot` and session-scoped tokens on workspace scope.
  - `AllowExtraTool`, `RemoveExtraTool`, `AllowExtraCommand`, `RemoveExtraCommand`, `SetModelPreference { scope, expected_version, kind, model, thinking, fallbacks }`, `UnsetModelPreference { scope, expected_version, kind }`: server-side policy merges with optimistic concurrency (`Conflict` on stale version, starting from `SupervisorPolicy::default()` if none is stored) that preserve all unrelated policy fields; duplicate allowlist adds and absent removals/unsets are idempotent; same authorization as `SetPolicy` (`ConfigureSupervisor`, operator for `Workspace`, `SessionRole::Owner` for `Project`, denied for `Principal::SupervisorBot`).
  - `ListDecisions { scope, since, limit }`: filtered by `readable_sessions()` and token scope; `Project` scope requires at least `SessionRole::Observer`.
  - `ResolveProposal { proposal_id, accept }`: requires operator authority or `SessionRole::Owner` on the target session/project for all proposal kinds and both accept/reject; denied for observers, session-scoped non-operator tokens, and `Principal::SupervisorBot`. Accepting `ProposeArchive` also authorizes `ArchiveAgentSession`; accepting `ProposeModel` with a run also authorizes `SetAgentRunModel`.
  - `RecordDecision { decision }`: bot/operator only, idempotent on `decision.id` and `dedupe_key`.

## CLI and UI

- **CLI**:
  - `loom-cli supervisor policy get (--workspace <id> | --project <id>) [--json]` (prints extra allowlists, `model_preferences` with thinking and fallbacks, and the read-only built-in/forbidden catalog in both plain text and `--json`)
  - `loom-cli supervisor policy set (--workspace <id> | --project <id>) [--expected-version <n>] [--afk <bool>] [--question-strategy simplest|escalate] [--deny-after <secs>] [--carry-on-message <text>] [--hung-watch <bool>] [--hung-threshold <secs>] [--usage-guard <bool>] [--usage-warn-pct <1..100>] [--policy-json <json>] [--json]`
  - `loom-cli supervisor policy allow-tool (--workspace <id> | --project <id>) --tool <name> [--expected-version <n>] [--json]`
  - `loom-cli supervisor policy deny-tool (--workspace <id> | --project <id>) --tool <name> [--expected-version <n>] [--json]`
  - `loom-cli supervisor policy allow-command (--workspace <id> | --project <id>) --command <name> [--expected-version <n>] [--json]`
  - `loom-cli supervisor policy remove-command (--workspace <id> | --project <id>) --command <name> [--expected-version <n>] [--json]`
  - `loom-cli supervisor policy set-model (--workspace <id> | --project <id>) --kind <k> --model <provider/model> [--thinking <off|low|medium|high|max>] [--fallback <provider/model> ...] [--expected-version <n>] [--json]`
  - `loom-cli supervisor policy unset-model (--workspace <id> | --project <id>) --kind <k> [--expected-version <n>] [--json]`
  - `loom-cli supervisor decisions [--workspace <id> | --project <id>] [--since <unix-ms>] [--limit <n>] [--json]`
  - `loom-cli supervisor resolve <proposal-id> (--accept | --reject) [--json]`
- **UI (`loom-ui`, native & web)**:
  - **Settings -> Supervisor**: workspace/project scope selector, toggles and thresholds per behaviour, editable carry-on message, optimistic-concurrency save, **Model preferences** section (free-text kind, live model catalog picker, optional thinking level, ordered multi-fallback list up to 8 fallbacks with add/remove controls, server-merged add/remove that preserves unsaved general-policy edits), and **Allowlists** section showing built-in/never-allowed catalogs plus server-merged add/remove controls for extra read-only tools and extra safe-shell programs (also preserving unsaved general-policy edits).
  - **Bot mode** (initial primary supervisor surface on this branch): away/live overview, open proposals with inline Accept/Reject, policy quick settings including editable carry-on message, decision feed, and below the feed the **Model preferences** and **Allowlists** cards.
  - **Inspector -> Supervisor**: overview-on-return counters (queried with `since = last_viewed_at` on return, with a `Show all` option), live refresh on `WorkspaceEvent::{SupervisorDecision, SupervisorProposalResolved}` and session/workspace switches, open proposals with Accept/Reject buttons, and journaled decision log.

## Out of Scope (Later Slices)

- Cleanup archive proposals after merges.
- Multi-model review execution (uses the `model_family` helper added here; area-based threshold when `protocol`/`storage`/`core` are touched).
- Engineering-lead loop across dependent sub-projects.
- Hatch-a-bot, playbooks, memory, routines, and bot-to-bot handoff (separate epic; this branch includes only a first bot-mode UI surface over the supervisor).
