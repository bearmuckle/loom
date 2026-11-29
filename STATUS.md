# STATUS — Supervisor Slice 1 (`#479`, slice 1 of `#475`)

Branch: `test/479-supervisor-slice-1` (test/experiment branch; no PR against `main`, nothing merged).
Base: `origin/main` (`d2b5edd`).

## Goal

Implement slice 1 of the built-in Loom supervisor (`#479`): pure policy and
decision engine (`loom-supervisor`), bot principal identity and capability
isolation, versioned policy storage, in-process protocol-only driver in
`loom-server`, journaled decisions and proposals, `loom-cli supervisor` verbs,
and `loom-ui` Settings → Supervisor + Inspector → Supervisor panel.

## What is in place

1. **`crates/loom-core`**
   - Added `Capability::ConfigureSupervisor` and `Capability::ReadSupervisorDecisions`.
   - Added `Principal::{Operator, Person, SupervisorBot}`, `SupervisorBotIdentity`,
     `supervisor_bot_participant_id`, `Author::SupervisorBot`, and
     `SupervisorDecisionId` / `SupervisorProposalId`.
2. **`crates/loom-supervisor` (pure, zero IO)**
   - `SupervisorPolicy` (versioned `schema_version = 1`, serde round-trip,
     unknown-field tolerance, v0 -> v1 migration, validation), `SupervisorScope`
     (`Workspace` / `Project` only), `AfkPolicy` (off by default),
     `HungWatchPolicy` (advisory, on by default), `UsageGuardPolicy` (advisory,
     on by default).
   - Fail-closed read-only classifier (`classify::is_read_only_tool_call`):
     explicit read-only tool allowlist plus `loom_core::ReadOnlyCommandPolicy`
     for `run_command`; never allows blanket shell tools or guesses from text.
   - Pure `decide(&SupervisorPolicy, &Observation, now) -> Vec<Action>` with
     closed `Action` enum (compile-time guarantee: no `Merge` or unconfirmed
     `Archive` variant), rules-only AFK question answerer, deterministic
     `derive_request_id` / `derive_decision_id` / `derive_proposal_id`,
     `project_proposals`, and `SupervisorOverview`.
3. **`crates/loom-model` & `crates/loom-protocol`**
   - Added `WorkspaceEvent::SupervisorDecision` and
     `WorkspaceEvent::SupervisorProposalResolved`.
   - Added `SupervisorRequest::{GetPolicy, SetPolicy, ListDecisions, ResolveProposal, RecordDecision}`
     and `SupervisorResponse::{Policy, Decisions, ProposalResolved, DecisionRecorded}`,
     with capability, session-role, access-target, and retryable-mutation mappings.
4. **`crates/loom-persistence`**
   - Added `supervisor_policies(scope_kind, scope_id, version, policy_json, updated_at)`
     table (schema version 24 with in-place v23 -> v24 migration) and
     `SupervisorRepository` with optimistic version conflict enforcement.
5. **`crates/loom-server`**
   - `InProcessBackend::connect_supervisor_bot` authenticates an ordinary
     `InProcessConnection` as `Principal::SupervisorBot` with
     `supervisor_bot_capabilities()`, denying `ArchiveAgentSession`,
     `DeleteAgentSession`, `IntegrateProjectChild`, `SetPolicy`,
     `ResolveProposal`, and all `SessionRole::Owner` requests with
     `ErrorCode::AuthorizationDenied`.
   - `SupervisorService`, `dispatch/supervisor.rs`, and `SupervisorDriver`
     (`supervisor_driver.rs`), spawned in `serve.rs` and dormant (0 requests)
     when no policy is saved.
6. **`crates/loom-cli`**
   - Added `loom-cli supervisor policy get|set`, `loom-cli supervisor decisions`,
     and `loom-cli supervisor resolve` with pinned snapshot tests.
7. **`crates/loom-ui`**
   - Added `SettingsSection::Supervisor` (workspace/project scope, per-behaviour
     toggles & thresholds, optimistic-concurrency save) and
     `InspectorTab::Supervisor` (overview on return, open proposals with
     Accept/Reject buttons, decision log), plus state unit tests.
8. **`docs/supervisor.md` & `docs/architecture.md`**
   - Documented slice 1 architecture, defaults, safety invariants, protocol,
     CLI, UI, and out-of-scope roadmap items.

## Out of scope (deferred to later slices)

- Model preferences, cleanup archive proposals after merge, multi-model review,
  engineering-lead loop, bot-mode main surface, playbooks, memory, routines,
  and bot-to-bot handoff.
