# Built-in Supervisor (Slice 1)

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
    files are intentionally out of scope in slice 1.
  - Pure `decide(&SupervisorPolicy, &Observation, now) -> Vec<Action>`
    returning a closed `Action` enum (`Approve`, `Reject`, `Answer`, `Direct`,
    `Notify`, `ProposeArchive`, `ProposeModel`, `ProposeReview`).
  - **Compile-time safety invariant**: `Action` deliberately has no `Merge` or
    `Archive` variant that runs without user confirmation. Archiving, model
    selection, and review can only ever be *proposed* and require explicit user
    resolution through `ResolveProposal`.
- **Bot principal & protocol boundary**:
  - The supervisor driver runs in-process inside `loom-server` holding an
    ordinary `InProcessConnection` authenticated as `Principal::SupervisorBot`
    with a narrow capability set (`supervisor_bot_capabilities()`).
  - The bot is denied `ArchiveAgentSession`, `DeleteAgentSession`,
    `IntegrateProjectChild`, `SetPolicy`, `AllowExtraTool`, `RemoveExtraTool`,
    `AllowExtraCommand`, `RemoveExtraCommand`, `ResolveProposal`, worker
    credential administration, and all `SessionRole::Owner` requests with
    `ErrorCode::AuthorizationDenied`.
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
| `afk.extra_read_only_commands` | `[]` | Up to 64 bare program names (`^[A-Za-z0-9][A-Za-z0-9._+-]*$`, no path separators) consulted **only** when `ReadOnlyCommandPolicy` does not accept a `run_command`. Rejects `FORBIDDEN_EXTRA_COMMANDS` (shells/wrappers, interpreters/runtimes/build tools, filesystem/process mutators, network/write-capable and positional-subcommand mutators) and rejects built-in programs (including `git`) so extras can never widen `git` or other built-in allowlists. Extra commands only permit `-h`, `--help`, `--version`, and `-V` as dash-options (rejecting `-v`, `-c`, `-e`, `-f`, `--exec`, `--eval`, `-o`, `--output`, etc.) plus non-option operands free of shell metacharacters, `..`, and absolute/drive paths. |
| `hung_watch.enabled` | `true` | Advisory only. Emits one `HungToolCall` notice per tool call past `hung_watch.threshold_secs` (default `300` s). |
| `usage_guard.enabled` | `true` | Advisory only. Evaluated for both workspace-level policies and active project-scoped policies (respecting project overrides of `warn_at_pct`, default `80`%). Emits one `UsageWarning` notice per threshold crossing per provider window. |

## Protocol & Authorization

- Capabilities: `ConfigureSupervisor`, `ReadSupervisorDecisions`.
- Requests (`ClientRequest::Supervisor`):
  - `GetPolicy { scope }`: operator (or supervisor bot) for `Workspace` scope; at least `SessionRole::Observer` (observers, participants, and owners who can read the project, plus operators and supervisor bot) for `Project` scope. Returns the policy plus a read-only `catalog` (`SupervisorAllowlistCatalog`: built-in read-only tools, built-in safe-shell programs, forbidden tools, forbidden extra commands) derived directly from the classifier's constants.
  - `SetPolicy { scope, expected_version, policy }`: `Conflict` on stale version; operator only for `Workspace` scope, `SessionRole::Owner` for `Project` scope; denied for `Principal::SupervisorBot` and session-scoped tokens on workspace scope.
  - `AllowExtraTool { scope, expected_version, tool }`, `RemoveExtraTool { scope, expected_version, tool }`, `AllowExtraCommand { scope, expected_version, command }`, `RemoveExtraCommand { scope, expected_version, command }`: server-side allowlist merges with optimistic concurrency (`Conflict` on stale version, starting from `SupervisorPolicy::default()` if none is stored) that preserve all unrelated policy fields; duplicate adds and absent removals are idempotent; same authorization as `SetPolicy` (`ConfigureSupervisor`, operator for `Workspace`, `SessionRole::Owner` for `Project`, denied for `Principal::SupervisorBot`).
  - `ListDecisions { scope, since, limit }`: filtered by `readable_sessions()` and token scope; `Project` scope requires at least `SessionRole::Observer`.
  - `ResolveProposal { proposal_id, accept }`: requires operator authority or `SessionRole::Owner` on the target session/project for all proposal kinds and both accept/reject; denied for observers, session-scoped non-operator tokens, and `Principal::SupervisorBot`.
  - `RecordDecision { decision }`: bot/operator only, idempotent on `decision.id` and `dedupe_key`.

## CLI and UI

- **CLI**:
  - `loom-cli supervisor policy get (--workspace <id> | --project <id>) [--json]` (prints extra allowlists and the read-only built-in/forbidden catalog in both plain text and `--json`)
  - `loom-cli supervisor policy set (--workspace <id> | --project <id>) [--expected-version <n>] [--afk <bool>] [--question-strategy simplest|escalate] [--deny-after <secs>] [--carry-on-message <text>] [--hung-watch <bool>] [--hung-threshold <secs>] [--usage-guard <bool>] [--usage-warn-pct <1..100>] [--policy-json <json>] [--json]`
  - `loom-cli supervisor policy allow-tool (--workspace <id> | --project <id>) --tool <name> [--expected-version <n>] [--json]`
  - `loom-cli supervisor policy deny-tool (--workspace <id> | --project <id>) --tool <name> [--expected-version <n>] [--json]`
  - `loom-cli supervisor policy allow-command (--workspace <id> | --project <id>) --command <name> [--expected-version <n>] [--json]`
  - `loom-cli supervisor policy remove-command (--workspace <id> | --project <id>) --command <name> [--expected-version <n>] [--json]`
  - `loom-cli supervisor decisions [--workspace <id> | --project <id>] [--since <unix-ms>] [--limit <n>] [--json]`
  - `loom-cli supervisor resolve <proposal-id> (--accept | --reject) [--json]`
- **UI (`loom-ui`, native & web)**:
  - **Settings -> Supervisor**: workspace/project scope selector, toggles and thresholds per behaviour, editable carry-on message, optimistic-concurrency save, and an **Allowlists** section showing built-in/never-allowed catalogs plus server-merged add/remove controls for extra read-only tools and extra safe-shell programs.
  - **Bot mode** (initial primary supervisor surface on this branch): away/live overview, open proposals with inline Accept/Reject, policy quick settings including editable carry-on message and the same Allowlists section, and decision feed.
  - **Inspector -> Supervisor**: overview-on-return counters (queried with `since = last_viewed_at` on return, with a `Show all` option), live refresh on `WorkspaceEvent::{SupervisorDecision, SupervisorProposalResolved}` and session/workspace switches, open proposals with Accept/Reject buttons, and journaled decision log.

## Out of Scope in Slice 1 (Later Slices)

- Model preferences (free-text model kinds building on `ProjectChildModelPolicy`).
- Cleanup archive proposals after merges.
- Multi-model review (model family derived from provider/model name; area-based threshold when `protocol`/`storage`/`core` are touched).
- Engineering-lead loop across dependent sub-projects.
- Hatch-a-bot, playbooks, memory, routines, and bot-to-bot handoff (separate epic; this branch includes only a first bot-mode UI surface over the slice-1 supervisor).
