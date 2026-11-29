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
    `IntegrateProjectChild`, `SetPolicy`, `ResolveProposal`, worker credential
    administration, and all `SessionRole::Owner` requests with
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
| `afk.read_only_auto_approve` | `true` | Only active when `afk.enabled = true`. Uses an explicit tool allowlist plus `loom_core::ReadOnlyCommandPolicy` (`ls`, `cat`, `git status`/`log`/`diff`, `rg`, etc.), validating `cwd` as a scoped relative path and failing closed on unknown `run_command` fields, `claude_code_permission`, and any arbitrary shell text. |
| `afk.question_strategy` | `escalate` | `escalate` leaves questions for the user; `simplest` answers using deterministic built-in rules only (no model calls in slice 1). |
| `afk.deny_after_secs` | `300` | Rejects non-read-only approvals after this delay with `afk.carry_on_message`. |
| `hung_watch.enabled` | `true` | Advisory only. Emits one `HungToolCall` notice per tool call past `hung_watch.threshold_secs` (default `300` s). |
| `usage_guard.enabled` | `true` | Advisory only. Evaluated for both workspace-level policies and active project-scoped policies (respecting project overrides of `warn_at_pct`, default `80`%). Emits one `UsageWarning` notice per threshold crossing per provider window. |

## Protocol & Authorization

- Capabilities: `ConfigureSupervisor`, `ReadSupervisorDecisions`.
- Requests (`ClientRequest::Supervisor`):
  - `GetPolicy { scope }`: operator (or supervisor bot) for `Workspace` scope; at least `SessionRole::Observer` (observers, participants, and owners who can read the project, plus operators and supervisor bot) for `Project` scope.
  - `SetPolicy { scope, expected_version, policy }`: `Conflict` on stale version; operator only for `Workspace` scope, `SessionRole::Owner` for `Project` scope; denied for `Principal::SupervisorBot` and session-scoped tokens on workspace scope.
  - `ListDecisions { scope, since, limit }`: filtered by `readable_sessions()` and token scope; `Project` scope requires at least `SessionRole::Observer`.
  - `ResolveProposal { proposal_id, accept }`: requires operator authority or `SessionRole::Owner` on the target session/project for all proposal kinds and both accept/reject; denied for observers, session-scoped non-operator tokens, and `Principal::SupervisorBot`.
  - `RecordDecision { decision }`: bot/operator only, idempotent on `decision.id` and `dedupe_key`.

## CLI and UI

- **CLI**:
  - `loom-cli supervisor policy get (--workspace <id> | --project <id>) [--json]`
  - `loom-cli supervisor policy set (--workspace <id> | --project <id>) [--expected-version <n>] [--afk <bool>] [--question-strategy simplest|escalate] [--deny-after <secs>] [--carry-on-message <text>] [--hung-watch <bool>] [--hung-threshold <secs>] [--usage-guard <bool>] [--usage-warn-pct <1..100>] [--json]`
  - `loom-cli supervisor decisions [--workspace <id> | --project <id>] [--since <unix-ms>] [--limit <n>] [--json]`
  - `loom-cli supervisor resolve <proposal-id> (--accept | --reject) [--json]`
- **UI (`loom-ui`, native & web)**:
  - **Settings -> Supervisor**: workspace/project scope selector, toggles and thresholds per behaviour, optimistic-concurrency save.
  - **Inspector -> Supervisor**: overview-on-return counters (queried with `since = last_viewed_at` on return, with a `Show all` option), live refresh on `WorkspaceEvent::{SupervisorDecision, SupervisorProposalResolved}` and session/workspace switches, open proposals with Accept/Reject buttons, and journaled decision log.

## Out of Scope in Slice 1 (Later Slices)

- Model preferences (free-text model kinds building on `ProjectChildModelPolicy`).
- Cleanup archive proposals after merges.
- Multi-model review (model family derived from provider/model name; area-based threshold when `protocol`/`storage`/`core` are touched).
- Engineering-lead loop across dependent sub-projects.
- Bot mode as a main surface, playbooks, memory, routines, and bot-to-bot handoff (separate epic).
