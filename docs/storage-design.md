# Durable state design

## Status

Loom stores durable backend state in one SQLite database with a single typed
schema, currently version 4. Loom is pre-1.0: a database written by a newer or
unknown revision is rejected unchanged and must be wiped, while versions in the
supported migration window (2 through 3) are upgraded in place by
`migrate_schema` (v3 adds persisted provider reasoning to the transcript; v4
adds the queued user-direction cursor and store). Keep migration steps small and
self-contained because they may be dropped again before 1.0. When the domain
model changes in a way the schema cannot absorb, bump the baseline version and
update the typed schema definitions together.

The persisted domain types live in the neutral `loom-core` and `loom-model`
crates: `loom-model` holds the agent, activity, tool, and event records that
reference model types, and `loom-core` holds the context, filesystem, and
process records. `loom-persistence` depends only on those neutral crates, and
the protocol contract re-exports the same types. This is a code-organization
change only; the serde representation of every persisted payload is unchanged,
so it needs no schema-version bump.

Per-run project-agent grants are stored as one versioned JSON payload
(`run_runtime_config.project_grants`), and delegated-task grants as
`delegated_tasks.permissions`. Both use Serde defaults: unknown keys are
ignored and missing keys default to disabled, so a new grant is a code change
rather than a schema change. JSON is otherwise reserved for small bounded
configuration or diagnostic payloads that are not used as query keys.

Wiping is always opt-in. A standalone `loom-server`, the CLI, and the desktop
client's installer inspect the database without modifying it; an unknown or
newer database is reported and wiped only when `--reset-state` is passed or the
user confirms an interactive prompt on a terminal. The desktop installer stops
the worker before it deletes the database. The wipe removes the database and
its SQLite sidecar files and refuses to run while another backend holds the
writer lock.

## Data model

Typed, indexed tables are the source of truth for workspaces, sessions, runs, attempts, messages, activities, approvals and other interactions, provider state, usage, checkpoints, and filesystem history. Query and ownership fields are represented as columns and indexed for the operations that use them. Growing histories are stored as ordered child rows rather than arrays inside aggregate JSON documents.

Transcript and tool state are deliberately shallow. A transcript message is one `run_messages` row; its model tool calls and its streamed fragment descriptors are versioned JSON payloads on that row (`tool_calls`, `fragments`). A logical tool call is one `run_tool_calls` row, and its execution attempts are a versioned JSON payload on that row (`attempts`). Message tool-call arguments and tool results are stored inline in those payloads, while streamed fragment bytes remain content-addressed so they stay compressed and deduplicated. An attempt keeps a result's contents only when they carry information the action does not, which means a successful result that exists nowhere else. Every other result—a workspace restatement, a command's stdout, or any failure—is stored without its contents, because the full output the model read is already kept as the transcript message, which is also what a resumed run replays. JSON is used here only for child collections that are always read and written with their parent; the query keys (run, message ordinal, tool-call id) remain columns. These JSON payloads tolerate added fields without a schema change.

Large immutable values—including message bodies, tool output, checkpoint file contents, and undo bytes—are stored in a shared content-addressed store inside SQLite. Equal content is deduplicated, small objects can be stored inline, and larger objects are compressed and chunked. Rows refer to content by hash; garbage collection removes content only after it becomes unreachable.

Runtime objects, locks, provider clients, filesystem watchers, and UI caches are reconstructed and are not persisted.

People the backend knows are `participants` rows. A credential a person's GitHub
sign-in issues is one `person_tokens` row: a 16-byte token id, the token's
32-byte digest, the participant it authenticates, and its issue time. The token
itself is never stored, and the row is removed with its participant.

The workspace-config JSON stores `project_agent_concurrency` with a serde
default of four (valid values are one through sixteen) and
`run_admission_timeout_secs` with a serde default of 1800 (valid values are 60
through 7200). Existing config blobs without either field remain readable, and
the settings need no separate SQLite schema change; the delegated-task table
already persists queued work. A project may have at most fifty queued or active
delegated tasks.

## Operational storage

Native UI clients use one user-level database at `$LOOM_STATE_DIR/loom/state.db`
(or the platform state-directory fallback), so workspaces and sessions remain
available regardless of the startup folder. Durable state uses typed, indexed
tables for workspaces, sessions, runs, transcripts, activities, filesystem
metadata and history, checkpoints, provider state, usage, policies, worker-node
configuration, and idempotency records. A session filesystem root is managed
separately from the workspace record and remains associated with its owning
session across backend restarts. Access tokens and repository/worktree contents
are not part of workspace configuration.

Workspace configuration is keyed by workspace ID and contains worker WebSocket
URLs, a monotonically increasing revision, and the session-card CPU pulse
threshold (default 5%). Browser clients keep only the bootstrap worker URL and
bearer token in origin-scoped `localStorage`, then fetch the full workspace
configuration from the backend. Because browser scripts can read
`localStorage`, deployments must trust scripts served from the same origin; the
bootstrap token is never sent to peer nodes as part of config distribution.
Native clients store each connected peer's access token separately in the
operating system credential store, scoped to the workspace ID and peer URL.
Configured peers are reconnected at startup when their matching credential is
available; peers without one remain offline until reauthenticated, and removing
a peer also deletes its local credential. There is no plaintext-file fallback:
if the OS store is unavailable, the peer remains connected for the current
session only and the UI warns that it will not reconnect after restart. Linux
uses Secret Service, which requires an available user session/keyring.

## Transactions and incremental writes

The backend uses one SQLite database with WAL journaling and `synchronous = FULL`. Persistent backend instances take an advisory owner lock, and graceful shutdown drains active run workers before final persistence and lock release.

Run checkpoints write the active run and its owning session, pending feed events, and changed filesystem data in one transaction. Transcript writes append new messages and streamed fragments; activity writes upsert stable IDs. A streamed fragment can reach storage before the run assigns its finished message a timeline ordinal, so the row it creates reserves one above every item the run already persisted, and the next checkpoint replaces it with the ordinal the run assigned; a placeholder therefore never holds the ordinal of another item. Filesystem checkpoints, edits, and ordered changes use keyed deltas tied to a generation, so a failed write remains dirty and can be retried. Undo has stable edit IDs, and checkpoint revision updates commit with the edit that changes them. Idempotency results commit with their durable mutations and become visible to the in-memory cache only after commit.

Approval and input commands are tied to a run attempt and expected control revision. The decision is persisted before the worker resumes. Recovery does not automatically replay an uncertain in-flight tool effect; it reports the unknown outcome and requires an explicit retry. Interrupted planning, model, or evaluation runs recover paused and hydrate their runtime only when needed. Runs with pending tool intent use the recovery path that checks that intent.

SQLite transactions cannot roll back physical filesystem writes. Current rollback checks protect against conflicting file revisions and files created after a checkpoint, but a crash between a disk write and its metadata commit can leave the two out of sync. Durable, hash-guarded filesystem write intents are a suggested future improvement.

## Reads, feeds, and retention

Session and run summaries are read independently of transcript and file contents. Transcript and output APIs support bounded keyset pages and byte ranges. Filesystem change pages query SQLite without loading all retained history or opening an unloaded workspace; refreshing a selected filesystem still checks for external changes.

Reconnect notifications are disposable indexed feeds with per-session and per-workspace cursors, retention boundaries, and a backend-instance epoch. A restart invalidates old cursors and causes an authoritative resync. Session and workspace events share a sequence while retaining their own scopes. Feed retention is bounded; filesystem change history keeps the newest 2,048 sequence entries. UUIDv7 retryable requests have a seven-day expiry horizon; UUIDv4 request IDs use a bounded response cache.

Transcript, checkpoint, and edit/undo history have no automatic retention limit. Archived sessions remain available, and undo history is not silently capped. Any future retention policy must protect active rollback dependencies and make loss of rollback capability explicit.

## Session build cache

Agent commands and session terminals run with
`CARGO_TARGET_DIR=<state>.build-cache/<session-id>`, so Cargo output lives
outside the checkout under the instance directory instead of accumulating in
each repository clone and project worktree. The cache is scoped per session (not
per repository) so parallel agents build independently; a compiler cache such as
sccache still deduplicates object compilation across them.

The cache has no size budget. It is reclaimed by lifecycle instead: archiving a
session removes its cache, deleting a session or project tree removes every
descendant's cache, and a startup sweep removes caches whose session no longer
exists or is archived, so a crash between the state change and the removal
cannot leak build output. Source and uncommitted work never live in the cache.
`loom-cli cache prune` is the repair tool for what those paths still left
behind: it lists each cache with its size and the state of its session, and
`--yes` removes only the caches of archived or vanished sessions.

## Session deletion

Archived sessions remain in durable state until they are deleted. An archived
session is immutable except for restore and deletion, and deletion or
retention-based auto-delete is the only way to remove it. A session that is not
a project root can only be deleted once it is archived.

A project root is deletable in any state. Its live work is cancelled first: the
manager's own run is interrupted, then every non-terminal sub-agent subtree is
cancelled through the child cancellation cascade. Deleting the root then removes
every descendant session of that project in one operation, resolved from the
same project snapshot and in the same cascade order as archiving. A request only
proceeds with every delegated task of the project terminal and no run that is
loaded in this process left non-terminal, so it either deletes the whole tree or
changes nothing. A run checkpoint without a loaded handle has no executor that
could keep writing, so it does not refuse the deletion; refusing on one would
make an archived session permanently undeletable after a crash between the
archive write and its run checkpoint. The session catalog removes a session in
any state, so no archive transition is synthesized for a tree on its way out.

A deletion removes physical state before it removes rows, in a fixed order:

1. Linked worktrees, deepest-first, through the parent session's `GitService`,
   so the parent's `.git/worktrees/<name>` registration is pruned with the
   checkout.
2. The deleted sessions' filesystem roots under
   `<session-root-base>/<workspace>/<session>/fs`.
3. The deleted sessions' build caches under `<state>.build-cache/<session>`.
4. The database rows.

Rows are deleted in an order that respects the `ON DELETE RESTRICT` edges:
`project_agent_messages` and `delegated_task_dependencies` before
`delegated_tasks`. Feed rows are deleted explicitly (`feed_events`,
`feed_session_meta`, and the matching `workspace_feed_events` rows, which carry
no session foreign key), because the feed is a disposable notification feed
rather than a cascade child. The `sessions` rows are deleted last; their
foreign keys cascade to runs, messages, activities, checkpoints, filesystem
records, hierarchy, tasks, and worktrees. Content queued by the cascade
triggers is reclaimed by the content garbage collector in the same
transaction.

Restoring an archived session returns it to `Idle` and keeps its rows,
transcript, checkpoints, filesystem root, and worktrees, so deletion is the only
terminal removal and the retention sweep stops considering it. The archived
subtree membership of a project root is recorded durably in
`archived_project_members`: one member row per archived descendant. The row's
`root_session_id` foreign key cascades with the root, while the member row
itself deliberately outlives the member session, so a member the sweep deleted
can still be detected. The rows are cleared when the root is restored or dropped
with the root. A restore request that finds a recorded member without a session
row is refused with the missing session ids and changes nothing. The table moves
the schema from version 15 to 16.

A linked worktree with changes or a lock refuses the deletion unless the caller
forces it. The automatic retention sweep skips such a project, logs the reason,
and retries later. The node-level repository clone cache
(`<session-root-base>.clone-cache`) is shared between sessions and is never
deleted with a session.

The archive-retention policy the sweep applies is one `archive_retention_policy`
row per database: a `retention_ms` window (`NULL` when retention is disabled,
7 days when unset) and the `force_discard_worktrees` flag. It is written in the same transaction as
the session settings, so a startup flag that overrides the stored policy, or a
`SetArchiveRetentionPolicy` request, is durable as soon as it is answered. A
restart applies the stored policy unless an explicit
`--archive-retention`/`LOOM_ARCHIVE_RETENTION` overrides and replaces it.

Deletions are durable across restarts. A restart does not recreate a deleted
filesystem root, re-register a deleted worktree, or restore deleted rows, so a
session that is absent from the database stays absent.

## Performance evidence

Synthetic warm same-process restore measured 6.03 ms p50 for 10,000 sessions/runs and 55.40 ms p50 for 100,000 sessions/runs. Those fixtures contain sparse filesystem/checkpoint rows and do not measure cold disk startup, UI construction, or dense active histories.

A run-checkpoint benchmark seeded 10,000 transcript rows and 10,000 activity rows. Five one-message/one-activity delta updates measured 1.69 ms p50 and 1.85 ms p95; full replacement checkpoints measured 1.135 s p50 and 1.153 s p95. This measures run checkpoint work; filesystem delta writes have behavioral tests but no separate timing benchmark.

## Supervisor policies (schema v24)

Schema version 24 (migrated in place from v23) adds a single table for the
built-in supervisor:

- `supervisor_policies(scope_kind, scope_id, version, policy_json, updated_at)`
  with primary key `(scope_kind, scope_id)` where `scope_kind` is `workspace`
  or `project`.
- Writes use optimistic concurrency (`expected_version`): saving against a
  stale version returns `ErrorCode::Conflict` without modifying the row.
- Supervisor decisions (`WorkspaceEvent::SupervisorDecision`) and proposal
  resolutions (`WorkspaceEvent::SupervisorProposalResolved`) are appended to
  the existing workspace event journal (`workspace_feed_events`) rather than a
  separate table.

See [`docs/supervisor.md`](supervisor.md) for policy versioning and driver
idempotency details.

## Suggested future improvements (non-goals)

These items are outside the implemented design:

- Add hash-guarded write intents to reconcile physical filesystem changes with SQLite commits after a crash.
- Load canonical model context from bounded pages; transcript browsing is already paged.
- Define explicit retention, storage-budget reporting, and deletion controls for transcript, checkpoint, and edit/undo history.
- Narrow remaining catalog, settings, and idempotency writes to touched-row batches; define the content garbage-collection cadence.
- Expand hard-crash and failure-boundary tests, including ambiguous filesystem outcomes.
- Measure cold OS/disk and UI startup, resumable-run hydration, and dense filesystem/checkpoint workloads.
