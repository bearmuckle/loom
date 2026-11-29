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
| `afk.read_only_auto_approve` | `true` | Only active when `afk.enabled = true`. Uses an explicit tool allowlist plus `loom_core::ReadOnlyCommandPolicy` (`ls`, `cat`, `git status`/`log`/`diff`, `rg`, etc.). Fails closed on everything else; never guesses read-only from arbitrary shell text. |
| `afk.question_strategy` | `escalate` | `escalate` leaves questions for the user; `simplest` answers using deterministic built-in rules only (no model calls in slice 1). |
| `afk.deny_after_secs` | `300` | Rejects non-read-only approvals after this delay with `afk.carry_on_message`. |
| `hung_watch.enabled` | `true` | Advisory only. Emits one `HungToolCall` notice per tool call past `hung_watch.threshold_secs` (default `300` s). |
| `usage_guard.enabled` | `true` | Advisory only. Emits one `UsageWarning` notice per threshold crossing per provider window at `usage_guard.warn_at_pct` (default `80`%). |

## Protocol

- Capabilities: `ConfigureSupervisor`, `ReadSupervisorDecisions`.
- Requests (`ClientRequest::Supervisor`):
  - `GetPolicy { scope }`
  - `SetPolicy { scope, expected_version, policy }` (`Conflict` on stale version)
  - `ListDecisions { scope, since, limit }`
  - `ResolveProposal { proposal_id, accept }`
  - `RecordDecision { decision }` (bot/operator only, idempotent on `decision.id` and `dedupe_key`)

## CLI and UI

- **CLI**:
  - `loom-cli supervisor policy get (--workspace <id> | --project <id>) [--json]`
  - `loom-cli supervisor policy set (--workspace <id> | --project <id>) [--expected-version <n>] [--afk <bool>] [--question-strategy simplest|escalate] [--deny-after <secs>] [--carry-on-message <text>] [--hung-watch <bool>] [--hung-threshold <secs>] [--usage-guard <bool>] [--usage-warn-pct <1..100>] [--json]`
  - `loom-cli supervisor decisions [--workspace <id> | --project <id>] [--since <unix-ms>] [--limit <n>] [--json]`
  - `loom-cli supervisor resolve <proposal-id> (--accept | --reject) [--json]`
- **UI (`loom-ui`, native & web)**:
  - **Settings → Supervisor**: workspace/project scope selector, toggles and thresholds per behaviour, optimistic-concurrency save.
  - **Inspector → Supervisor**: overview-on-return counters, open proposals with Accept/Reject buttons, and journaled decision log.

## Out of Scope in Slice 1 (Later Slices)

- Model preferences (free-text model kinds building on `ProjectChildModelPolicy`).
- Cleanup archive proposals after merges.
- Multi-model review (model family derived from provider/model name; area-based threshold when `protocol`/`storage`/`core` are touched).
- Engineering-lead loop across dependent sub-projects.
- Bot mode as a main surface, playbooks, memory, routines, and bot-to-bot handoff (separate epic).
