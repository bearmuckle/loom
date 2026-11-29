# MCP control plane (`loom-mcp`)

`loom-mcp` is an MCP server that mirrors `loom-cli` over streamable HTTP, with a
stdio transport for a local MCP host. It is a client of the existing versioned
WebSocket protocol: it embeds no backend, opens no SQLite database, and changes
nothing about the worker or its auto-update path. Each MCP tool call runs one
`loom-cli` verb through the same client seam `loom-cli` itself uses, so
behaviour and exit meanings match [`docs/headless-client.md`](headless-client.md)
byte for byte, including the no-secrets rule. A client that follows a session
gets a notification when it blocks or reaches a terminal state, so it does not
have to poll blindly.

## What it is not

- It is not a second backend and not a second protocol. The worker's WebSocket
  surface stays the single control plane; this server is one more client of it,
  like `loom-cli` and `loom-ui`.
- It does not replace `loom-cli` or the worker WebSocket.
- Destructive verbs stay out: `session delete`/`delete`, `retention set`,
  `providers set-key`, and `providers remove` are not exposed, because the MCP
  host approves one call at a time and those verbs are operator-level.
- It is not a notification service for sessions nobody follows: a client that
  wants notifications asks for them by subscribing to a session (see
  [Following a session](#following-a-session)), and polling `status` and the
  event resources stays valid when it does not.

## Run

```sh
cargo run -p loom-mcp --bin loom-mcp -- \
  --connect ws://127.0.0.1:8765/ws --token-file ~/.config/loom/token
```

The worker URL and token file resolve exactly like `loom-cli`: `--connect` /
`LOOM_URL` (default `ws://127.0.0.1:8765/ws`), and `--token-file` /
`LOOM_TOKEN_FILE` (default `<state dir>/<host>_<port>/token`). There is
deliberately no `--token` flag, so the secret never appears on a command line.

## Transport

- **Streamable HTTP** (default): `POST /mcp` is the JSON-RPC endpoint. Bulk
  responses are `application/json`.
  - `initialize` assigns an `Mcp-Session-Id` response header. A client keeps it
    and sends it back on every later request; the session id is what ties a
    request to that client's server-to-client stream.
  - `GET /mcp` with `Accept: text/event-stream` and the `Mcp-Session-Id` header
    is the server-to-client stream: notifications are SSE `message` events, and
    a keep-alive comment holds the stream open while nothing happens. A `GET`
    without the session header is `400`; one that only accepts
    `application/json` is `406`.
  - `DELETE /mcp` with the session header ends the session: its stream detaches
    and every session it followed stops being watched. `204` is the answer.
  - A `POST` without a session header is still served, and every tool and
    resource works, but nothing can be followed because there is no stream to
    deliver a notification to. Polling stays valid.
- **stdio**: `--stdio` serves newline-delimited JSON-RPC on stdin/stdout for a
  local MCP host. Stdout is also this transport's server-to-client stream, so a
  notification is written there between responses. Stdio is one MCP session
  named `stdio`. Stdio trusts the local caller, because a process that can
  launch the binary can already read the token file; the bearer check belongs
  to the HTTP listener.

## Bind and TLS

The default bind is loopback, `127.0.0.1:8766`. A non-loopback bind is an
explicit operator decision and requires either TLS or an explicit plaintext
opt-in:

```sh
# Tailnet / WireGuard address (CGNAT range), with TLS:
loom-mcp --bind 100.64.0.1:8766 --tls-cert cert.pem --tls-key key.pem \
  --connect wss://worker.example/ws --token-file token

# Tailnet / WireGuard address, plaintext on a trusted overlay only:
loom-mcp --bind 100.64.0.1:8766 --allow-insecure-remote \
  --connect ws://100.64.0.2:8765/ws --token-file token
```

`--tls-cert` and `--tls-key` have the same shape as the worker and must be given
together. `--allow-insecure-remote` logs a warning and also permits a plaintext
`ws://` connection to a non-loopback worker. The unspecified address
(`0.0.0.0`/`::`) is never a silent default and follows the same non-loopback
rule. To bind a specific overlay interface, bind its address rather than
`0.0.0.0`; `ip -brief addr` shows the interface addresses.

## Auth and secrets

The only credential is the operator bearer token from the same `--token-file`
path `loom-cli` uses. No second, weaker secret is minted.

- HTTP clients present `Authorization: Bearer <token>` on `/mcp`; the listener
  compares it in constant time against the operator token and returns `401`
  otherwise. `/health` stays open.
- The same token authenticates the worker WebSocket connection.
- The token and provider API keys are never printed, logged, returned in a tool
  result or resource, or named in a tool schema. `providers list` and
  `models list` print no secrets.

## Tools

One tool per first-slice verb:

| Tool | `loom-cli` verb | Mutating |
| --- | --- | --- |
| `ls` | `ls` | no |
| `status` | `status` | no |
| `doctor` | `doctor` | no |
| `wait` | `wait` | no |
| `result` | `result` | no |
| `project_tree` | `project tree` | no |
| `project_worktrees` | `project worktrees` | no |
| `run` | `run` | yes |
| `project_create_sub_project` | `run --project` | yes |
| `send` | `send` | yes |
| `approve` | `approve` | yes |
| `deny` | `deny` | yes |
| `archive` | `session archive` | yes |
| `models_list` | `models list` | no |
| `providers_list` | `providers list` | no |
| `copilot_login_start` | `providers login` | yes |
| `copilot_login_status` | `providers login-status` | yes |

Every tool result carries `exit_code` and `ok` in its structured content, with
the verb's text output in `output`, so the exit meaning is the one
`loom-cli` documents. Mutating tools are annotated `destructiveHint` and read
tools `readOnlyHint`, so the MCP host can approve or reject each mutating call;
authentication never auto-allows `run`/`project_create_sub_project`/`send`/
`approve`/`deny`/`archive`/`copilot_login_start`/`copilot_login_status`.
`copilot_login_start` and `copilot_login_status` return only the public
device-login payload and status (never a token) and enforce the same `wss://` or
loopback `ws://` rule as `loom-cli` (not overridable by
`--allow-insecure-remote`). `copilot_login_start` defaults `no_wait` to `true`
and rejects `no_wait: false` (and `timeout`) so the caller can show the returned
`url` and `user_code` to a person and then poll with `copilot_login_status`.

`wait` is the tool a supervisor polls, and one call is bounded to 25 seconds
because the transport bounds one JSON-RPC request (30 seconds by default). A
blocked run is `exit_code: 3` with `data.blocked` and the exact
`data.approve_command`; a terminal run is `exit_code: 0` with `data.terminal`
and the outcome in `data.state`; a run that is still working answers
`exit_code: 4`. Repeat the call for a longer wait, or follow the session (see
below) and skip the polling.

`project_create_sub_project` is the sub-project creation `loom-cli` offers: it
runs `run --project <root>` and therefore also starts one run in the created or
reused sub project. Node creation without a run does not exist in the CLI, so
this tool does not invent it.

## Resources

Session logs are MCP resource templates, equivalent to `events` and `peek`:

- `loom://sessions/{session_id}/events` (optional `?after=<sequence>`), with a
  `gap` report when a snapshot cannot carry the whole window.
- `loom://sessions/{session_id}/peek` (optional `?lines=<n>`).

They return the same JSON objects `loom-cli events|peek --format jsonl`
produces, without any credential.

## Following a session

`resources/subscribe` on `loom://sessions/{id}/events` is how a client follows a
session, so it does not have to poll `status` or the event resources blindly.
Only the bare events uri can be subscribed to: a `?after=` cursor names a
window, not a session. One MCP session follows at most 64 sessions at a time;
`resources/unsubscribe` stops one, and `DELETE /mcp` stops all of them.

The steps, over streamable HTTP:

1. `initialize` on `POST /mcp`, and keep the `Mcp-Session-Id` response header.
2. `GET /mcp` with that header and `Accept: text/event-stream`, which opens the
   server-to-client stream.
3. `resources/subscribe` with `{"uri":"loom://sessions/<id>/events"}`, which
   answers `{}`. Following then runs the bounded `loom-cli wait` verb in the
   background; it does not change the worker, the run, or the transcript.
4. Read the stream. A notification is an SSE `message` event whose data is one
   JSON-RPC notification.

Over stdio, step 2 is the stdout stream the process already writes, and the MCP
session is `stdio`.

A run that blocks on an approval or a question produces one
`notifications/message` with `params.logger: "loom.session"`, `level: "warning"`
and this `data`:

```json
{
  "event": "blocked",
  "session": "<session-id>",
  "until": "terminal",
  "state": "awaiting_approval",
  "run_id": "<run-id>",
  "attempt_id": "<attempt-id>",
  "tool_call_id": "<tool-call-id>",
  "approve_command": "loom-cli approve --run <run-id> --tool-call <tool-call-id>",
  "revision": { "attempt_id": "<attempt-id>", "control_revision": 3, "action_sequence": 0 },
  "run": { "id": "<run-id>", "task": "...", "model": "...", "state": "awaiting_approval" },
  "blocked": true,
  "terminal": false
}
```

One blocked episode is reported once: the run, the attempt, and the tool call or
question identify it, so a run that stays parked is not announced every few
seconds, and a decision that the client approves itself is followed by the
terminal notification instead.

A run that reaches a terminal state produces one `notifications/message` with
`level: "info"` and `"event": "terminal"`, the same fields, `terminal: true`,
and `state` naming `completed`, `failed`, or `cancelled`. The subscription ends
there, because a run that is over cannot change again; subscribe again to follow
the session's next run.

A session the worker no longer reports produces `"event": "gone"` at
`level: "error"`, and a watcher whose rounds all failed against the worker
produces `"event": "watch_failed"` at `level: "error"` with the exit code and
the failure count. Both end the subscription rather than polling forever.

Each of those notifications is accompanied by
`notifications/resources/updated` for the subscribed uri, so a client that only
handles resource updates re-reads the transcript and still learns what happened.

The server declares the `logging` capability and answers `logging/setLevel`; a
client that asks for `error` then only receives the failure notifications.

Polling stays valid: notifications are best effort, a notification published
while no stream is attached is dropped, and `status`, `wait`, and the event
resources always report the same state. Nothing about a notification is a
secret: it carries ids, state words, the task text and model the run already
reports, and never a token, key, or credential reference.

## Read-only mode

`--read-only` exposes only `ls`, `status`, `doctor`, `wait`, `result`,
`project_tree`, `project_worktrees`, `models_list`, `providers_list`, and the
log resources. `run`, `project_create_sub_project`, `send`, `approve`, `deny`,
`archive`, `copilot_login_start`, and `copilot_login_status` are removed from
the tool list and refused if called anyway. Following a session stays available,
because it changes nothing on the worker.
