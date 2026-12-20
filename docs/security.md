# Security and trust model

The backend can execute commands, access valuable repository and session
data, call remote model providers, and use configured credentials. A remote
connection is never implicitly trusted.

## Requirements

- Bind local-only servers to a local transport by default.
- Require explicit opt-in before listening on a network interface.
- Authenticate remote clients and authorize each workspace/session.
- Scope filesystem access to the active session's filesystem root.
- Make command execution policy visible and configurable.
- Treat environment variables, command output, file contents, repository
  instructions, model output, and tool responses as untrusted data.
- Treat prompt injection in repositories, issues, web pages, and tool output
  as untrusted instructions; it must not silently override system policy or
  user approvals.
- Keep provider credentials in a backend secret store or OS credential
  facility and expose only opaque credential IDs to clients.
- Never transmit secrets as part of ordinary workspace snapshots or logs.
- Durable state contains credential references and provider metadata only;
  raw API keys are resolved in memory for a provider call and are not
  serialized in the event journal, health errors, or protocol responses.
- The SQLite state database is durable application state, not an encrypted
  secret vault. The standalone server keeps one instance directory per bind
  address, created owner-only (mode 0700), which defaults to
  `<state-dir>/<instance-name or bind-key>` and holds the database, the
  default token file (mode 0600), and the files derived from the database path:
  the credential file, the session roots, the cached clone mirrors, and the
  owner lock. Deployments must place it and any credential store under the
  backend user's protected data directory and use filesystem permissions
  appropriate to the deployment.
- Provide cancellation and resource limits for processes, streams, model
  calls, and tasks.
- Record security-relevant actions without recording secret values.
- Support revoking a client/session without restarting the backend.

M4's standalone service uses opaque bearer tokens stored as SHA-256 digests
in memory. Native clients present the token in an `Authorization: Bearer`
header; browser `WebSocket` clients, which cannot set handshake headers, pass
it in a `loom.bearer.<token>` subprotocol so credentials never appear in the
connection URL (and therefore not in logs, referrers, or the address bar).
Issued-token debug output is redacted, authentication failures do not echo the
supplied token, and authorization headers are not copied into protocol events. Revocation is checked on every request, including requests
from an already-upgraded WebSocket. Token grants can restrict capabilities,
workspaces, and sessions; an unrestricted grant is an explicit deployment
choice rather than an implicit network default. Without `--token` or
`--token-file` the standalone server keeps its bearer token in
`<instance-dir>/token`: it generates a `loom-<uuid>` value there on first start,
writes it with mode 0600, and reuses it on later starts. The path is always
logged, generation is logged as a warning, and the value itself is printed only
when stdout is a terminal, so it is not captured by `journald` or container
logs.

A GitHub sign-in yields a second, different credential. The worker mints it for
the person who signed in, returns it once on the poll that reports the sign-in,
and keeps only its SHA-256 digest in the `person_tokens` table; the value is
never logged, never written to durable state, and never shown to another
connection. It is bound to that participant, so it is governed by the session
roles that person holds rather than by operator authority, it adopts no
ownerless session, and it cannot resume an identity it is already bound to. A
sign-out revokes and deletes it, the worker keeps at most eight per person and
revokes the oldest beyond that, and a listener restores the stored digests when
it starts, so a restart does not end a person's sign-in.

The credential is a bearer secret on the client, so the client keeps it apart
from the non-secret identity store: the native client writes its own file with
mode 0600, and the browser client keeps it in `localStorage`. `localStorage` is
not a secret vault — any script running on the UI's origin can read it — so a
deployment that serves the browser UI must serve it from an origin it trusts,
and a person who suspects their credential was taken signs out, which revokes
it on the worker. A client presents the credential only over `wss://` or a
loopback `ws://` connection, since anything else would put it on the wire in
the clear, and a worker that refuses it makes the client forget it instead of
retrying with it. An operator that wants no personal credentials keeps
`--no-github-sign-in`, which refuses the credential-less upgrade they need.

The service binds to `127.0.0.1` by default. Binding a non-loopback address
requires an explicit `--bind` choice; the bearer token defaults to the instance
token described above, and `--token` or `--token-file` override it. The server
can also terminate TLS itself: `--tls-cert` and `--tls-key` are required
together and make the listener serve `wss://`, with `/health` over TLS as well.
Without TLS, the bind refuses a non-loopback address unless the operator passes
`--allow-insecure-remote`, which logs a warning naming the flag that permitted
the listener. That refusal is a deliberate compatibility change: a plaintext
remote listener, and a native client sending its token to one, now need either
TLS or that explicit opt-in. Loopback is always allowed without either. A
listener that is plaintext because of the opt-in carries the bearer token and
every protocol frame in the clear and must not be exposed directly to an
untrusted network; TLS termination may still be supplied by an external
deployment boundary instead of by the server itself.

A client connecting to a `wss://` worker whose certificate is issued by a
private or self-signed CA adds that CA to its OS trust roots with
`--ca /path/to/ca.pem` or the `LOOM_TLS_CA` environment variable. The addition
is additive: certificate verification is never disabled, and there is
deliberately no accept-any-certificate option. The client likewise refuses
plaintext `ws://` to a non-loopback worker unless it is given
`--allow-insecure-remote`.

## Fleet Mesh cryptography and pairing

Multi-worker fleets replicate signed state (`FleetState`) and encrypted secrets
(`FleetVault`) directly between workers with no central server:

- **Per-worker identity:** each worker generates a persistent `Ed25519` +
  `X25519` keypair in `<instance-dir>/worker.key` (mode `0600`).
- **Signed state convergence:** every `FleetState` entry is signed with the
  fleet `Ed25519` signing key (domain-separated per map) and verified before
  CRDT merge. Revocation and retirement tombstones dominate active records.
- **Encrypted `FleetVault`:** shared provider API keys and GitHub repository
  credentials are encrypted with a random 256-bit DEK (`AES-256-GCM`), wrapped
  per active worker via ephemeral `X25519` + `HKDF-SHA256` + `AES-256-GCM`.
  Ciphertexts replicate only between workers (`vault` is stripped before
  returning `FleetState` to clients). Retiring a worker re-keys every active
  secret without the retired host and reminds the operator which external
  credentials to rotate if the host was lost or compromised.
- **Single-use `#fragment` pairing:** device pairing links encode
  `#join=<seeds>&enroll=loom_pair_...` exclusively in the URL fragment, never
  in query parameters (legacy `?token=` links are rejected). The browser strips
  the fragment from `window.location` before any network call, redeems the
  single-use code over WebSocket for a per-device `loom_dev_...` token whose
  SHA-256 digest is replicated to all fleet workers, and can be revoked
  fleet-wide in one click.

## Agent permissions

Tool permissions should be typed and policy-driven rather than inferred from
the UI. At minimum, distinguish:

- Reading files and searching the session filesystem.
- Writing or deleting files.
- Running commands and choosing their environment.
- Accessing the network.
- Reading or forwarding credentials.
- Installing dependencies or changing tool configuration.
- Creating commits, branches, worktrees, or other source-control mutations.
- Starting child agents or spending additional model budget.

The user should see why an action requires approval, which workspace, session,
and repository resources it affects, and what the agent requested. Policies
may allow automatic approval for low-risk actions, but high-risk operations
remain explicit by default.

The first release does not need a complete multi-user identity system, but it
must have an explicit trust boundary so one can be added without redesigning
the protocol.

The backend enforces the local boundary with canonical session roots,
traversal and outside-root symlink rejection, revision-checked edits,
session-scoped task working directories, and session ownership checks for
terminal and task control requests. Workspace membership does not grant
filesystem access by itself. A session root is a path-ownership boundary, not
a promise of OS-level process sandboxing. Whether a command executes on a host
account or inside a container is a deployment choice, documented in
[deployment](deployment.md) together with the persistence, lifecycle, and
network policy it implies. The default `ApprovalPolicy`
allows reads and destructive actions, pauses writes and commands for approval,
and requests approval for network actions. `destructive` is a classification
for audited, hard-to-reverse actions rather than a refusal: the shipped presets
allow it, and a user who wants a gate sets that dimension to
`RequireApproval`, which prompts per instance. `Deny` remains part of the model
and the agent still enforces it, for a deployment that wants a hard refusal.
The policy evaluation is included in the agent event
stream before a tool executes, and a denial is reported to the client as that
evaluation (with its reason) plus a failed tool result carrying the same
reason, so it is never a silent failure. The UI's optional Auto approve mode
allows writes, commands, network actions, and destructive actions without
prompting.

Exactly two built-in tools are classified as destructive, and the default
policy and Auto approve mode both allow them:

- `github_push_branch` publishes local commits to the origin remote. Published
  commits can be fetched or mirrored by others before any force-push, so the
  action is not locally reversible. The same tool can also delete a remote ref
  (or, with `tag`, push or delete a remote tag), which removes something other
  clones may already depend on.
- `github_remove_labels` is a remote DELETE that can drive remote automation,
  even though labels themselves can be re-added.

The classification exists so a user can decide about those two calls: setting
the destructive dimension to `RequireApproval` prompts for each call, and
setting it to `Deny` refuses them outright.

`run_command` is deliberately *not* destructive. The `Command` kind already
requires approval by default, builds and tests are routine and repeatable
rather than audited hard-to-reverse actions, and classifying every command as
destructive would put each build and test in the same bucket as the two tools
above.

The `decide` tool asks the Jev decision model for one choice per closed
question. It is classified as a read: it changes nothing, it runs without an
approval prompt under the default policy, and it cannot approve, execute, or
write. Its answer is advisory text for the agent, never a fact and never a
substitute for an approval: the worker does not resolve a pending approval from
a decision, and a tool result the agent later observes can contradict it. Jev
failures are bounded and local to the tool: no decision call can fail a run. The
tool is not advertised at all when the workspace switch is off or no decider
credential resolves on the worker.

A session's approval policy is configurable per session. A client can gate
destructive actions with the `SetSessionApprovalPolicy` request (capability
`ConfigureApprovalPolicy`), which replaces all five kind decisions and
optionally records the session's `auto_approve_actions` preference: setting the
destructive dimension to `RequireApproval` prompts per instance, and setting it
to `Deny` is a hard refusal. Without that explicit change the destructive
dimension stays allowed, as in both shipped presets. The UI exposes the default
policy and Auto approve mode, both of which allow destructive actions.

M3 makes context and resource boundaries visible as structured state. Input
context is assembled from system instructions, repository instructions, task,
summaries, and conversation items; optional conversation items may be
compacted, but required items produce an explicit context-limit error.
Session time, token, tool-call, and cost budgets emit limit events and end a
run rather than silently truncating output, switching providers, or bypassing
approval policy.

The `web_search` tool is a network action and therefore follows the same
default approval requirement. It fetches a bounded server-rendered search page
from the built-in HTML search endpoint, or from an operator-configured
`LOOM_WEB_SEARCH_ENDPOINT`; the endpoint is deployment configuration rather
than model-controlled input. Search results are untrusted remote content, are
returned as bounded structured citations, and may be restricted to explicit
hostnames by the tool request. Page retrieval and arbitrary URL fetching are
not implied by this tool.

The `github_fetch` tool is a network action too, and it is the one that keeps a
checkout's view of its remote honest. Loom deliberately does not write the
connected account's token into the checkout's Git configuration, so an agent's
own `git fetch` or `git push` has no credentials and fails on a private
repository. `github_fetch` therefore sends the connected account's token to the
checkout's `origin` remote and writes only the local `refs/remotes/origin/*`
remote-tracking refs: nothing is published to the remote, and a private
repository needs a connected account with access to it. `github_push_branch` is
the tool that publishes commits, under its own write grant.

That refresh does not need a tool call to start. A run start fetches every head
of the `origin` remote of the session's single attached checkout with the
connected account token, under a bounded deadline, and appends how far that
checkout's base has drifted from the fetched default branch to the run's
repository instructions. The measurement is advisory: a fetch that fails or
exceeds the deadline is recorded as unknown drift and never blocks the run, and
the cached `origin/*` refs are not used as a stand-in for it. A session that
runs long enough to drift again, or whose run-start refresh failed, refreshes
explicitly with `github_fetch`. `github_push_branch` measures the same drift
before a branch push, and a force-with-lease rewrite of a base that is behind
`origin` is refused while the remote is still untouched, naming `github_fetch`
and the rebase that resolves it.

The backend owns and canonicalizes each session filesystem root, rejecting
traversal and outside-root symlinks. Workspace authorization governs access to
workspace metadata and session membership; session authorization governs
filesystem, process, and run operations. Deployments must also constrain the
backend process account and filesystem permissions. A full per-user
identity/invitation system and encrypted secret vault remain deferred.

M5 adds no new trust boundary. The client reads only backend-authoritative,
session-scoped filesystem, diff, task, and evidence projections. File previews
and diffs are bounded and cannot mutate the session filesystem; existing
agent tools, approval policies, canonical path checks, and VCS argument
validation remain the authority for mutations.
Repository instructions and context references are displayed as untrusted data
and do not change approval policy.
