# Deployment

The standalone `loom-server` backend can run on a host or in a container. This
document records where agent commands execute, which account and environment
they inherit, what durable state survives a restart, and which network access is
intended. It records what the backend and the published image do, not what a
deployment could add on top of them. The trust boundary itself is in the
[security and trust model](security.md).

## A worker installed by the desktop client

The native `loom-ui` client does not embed or own a backend. On first run its
setup wizard can install one on this machine, so the sections below apply to
it too: agent commands run on the host as the desktop user, with the worker's
environment.

- The worker runs from `<state-dir>/server/<tag>/loom-server`, installed from
  the latest `bearmuckle/loom` release after its archive matches the release's
  `SHA256SUMS`. `--server-binary`/`LOOM_SERVER_BINARY` names an executable to
  run instead of downloading.
- It binds `127.0.0.1:8765`; nothing listens beyond loopback.
- Its bearer token lives in `<state-dir>/local-worker/token` (mode `0600`) and
  is passed with `--token-file`, never on the command line.
- Its state database is `<state-dir>/state.db` (`--persistence`), the same file
  the client used before it ran a separate worker, so existing sessions carry
  over. `--reset-state` deletes it during the install; without it an
  incompatible database stops the worker and the client reports the failure.
- On a host with a user systemd, `~/.config/systemd/user/loom-server.service`
  supervises the worker and linger is enabled, so it starts at boot and
  survives a reboot. The client only connects to it and never stops it.
  Without a user systemd the worker runs as a detached process with a pidfile
  under `<state-dir>/local-worker/`, which does not survive a reboot. The
  service inherits the systemd user environment, not the shell that launched
  the client: put `LOOM_*` provider variables in the unit or in
  `systemctl --user set-environment`, or configure providers in the client.
- The client remembers the worker it set up, including a remote worker's URL
  and token, and reconnects on later launches. `--remote` overrides that.

## Worker auto-update

A worker running from a Loom-managed install
(`<state-dir>/server/<tag>/loom-server`) updates itself from stable releases:

- It checks shortly after start and then every six hours. The intervals are
  `LOOM_UPDATE_INITIAL_SECS` and `LOOM_UPDATE_INTERVAL_SECS` (the period has a
  60 second floor).
- Only a stable release newer than the running one is considered. The archive
  is verified against the release's `SHA256SUMS` before it is installed beside
  the running version.
- The switch waits until no agent run is queued or executing for three
  consecutive ten-second samples, so work is not interrupted.
- Under a systemd user unit, `ExecStart` is rewritten to the new tag and the
  unit is restarted with `--no-block`; the worker's SIGTERM path stops it
  cleanly. A detached worker starts the new binary with `--restart-after
  <pid>`, waits for the old process to exit, and is recorded in the pidfile.
- `--no-auto-update` or `LOOM_NO_AUTO_UPDATE=1` disables all of it. A container,
  a development build, and a server started from an arbitrary path never
  replace themselves; update those through their image or package.

A download reaches `api.github.com` and GitHub's release asset hosts. A client
installed from an archive, AppImage, or `.deb` may ship `loom-server` next to
itself, but the setup install still puts its own copy under the state
directory so the service has a stable path.

## Notifications

The client sends a system notification when an agent finishes or fails, asks a
question, or waits for approval, for any session of the open workspace. The
session on screen is not announced while its window has focus. Clicking a
notification opens the session.

- The desktop client has them on by default.
- The browser client has them off until **Settings → Appearance →
  Notifications** is switched on and the browser grants permission. The tab has
  to stay open. Some mobile browsers do not allow notifications from a page.

## AppImage launcher entry

On start, the AppImage writes `loom-ui.desktop` and the Loom icon under
`$XDG_DATA_HOME` (`~/.local/share`), so Loom appears in the application menu with
its icon and handles `loom://` links. It rewrites them when the image moves.
`LOOM_NO_DESKTOP_INTEGRATION=1` leaves the desktop untouched.

## Client auto-update

The native client checks for a newer stable release 30 seconds after it starts
and then every six hours. Downloads are verified against the release's
`SHA256SUMS`.

| Install | What happens |
| --- | --- |
| AppImage | The image file is replaced. |
| Release archive, or `install.sh --client` | `loom-ui` and the `loom-server` beside it are replaced. |
| `.deb`, or a directory the user cannot write | The sidebar says a newer release exists; update it with the package manager. |
| Development build | No check. |

After a replacement the sidebar shows **Restart to update**. Nothing restarts on
its own; the new version is also used on the next ordinary start.
`LOOM_NO_AUTO_UPDATE=1` disables the check. The browser client is updated by its
own deployment.

### Protocol 12 upgrade

Protocol 12 replaces the JSON wire with binary frames and accepts no older
client. A worker that updates itself across this change refuses every 11.x
client, so upgrade the desktop, CLI and MCP clients with it; the browser client
is updated by its own deployment. Release notes for the first protocol 12
release must name it as the minimum client version.

## Installing from a release

`scripts/install.sh` installs a release on Linux (x86_64, aarch64). It
is attached to every release and published with the browser client, so either
URL serves the same script:

```sh
curl -fsSL https://github.com/bearmuckle/loom/releases/latest/download/install.sh | sh
curl -fsSL https://bearmuckle.github.io/loom/install.sh | sh -s -- --client
```

By default it installs `loom-server` into `~/.local/bin`; `--client` installs
`loom-ui` and the `loom-server` that its archive carries. Other options are
`--version <tag>`, `--prefix <dir>` (binaries go in `<dir>/bin`), `--dry-run`
and `--uninstall`; `LOOM_VERSION` and `LOOM_PREFIX` stand in for the first two.

- The release is found from the `releases/latest` redirect, so the GitHub API's
  rate limit does not apply.
- The archive is downloaded, checked against the release's `SHA256SUMS`, and
  only then unpacked. A mismatch or a missing entry installs nothing.
  `install.sh` is itself listed in `SHA256SUMS`.
- It never runs `sudo`: a prefix it cannot write to is an error. It never edits
  a shell profile; when the install directory is not on `PATH` it prints the
  line to add.
- Running it again upgrades, replacing each binary in one step. `--uninstall`
  removes the binaries and leaves a worker's state alone.
- Release artifacts target Linux (`x86_64`, `aarch64`) plus the hosted browser
  PWA; Windows and macOS native builds are not published. To set up a worker on
  another Linux machine, see the next section instead.

`sh scripts/install.test.sh` runs the script against local fake release assets.

## A worker as a service

On Linux with systemd, `--service` turns the machine into a worker:

```sh
curl -fsSL https://github.com/bearmuckle/loom/releases/latest/download/install.sh | sh -s -- --service
```

- Run it as the user agent commands should run as. It needs no root.
- It installs `~/.loom/server/<tag>/loom-server`, creates `~/.loom/token` when
  absent, keeps state in `~/.loom/state.db`, and starts the systemd user unit
  `loom-server.service`.
- It enables lingering, so the worker starts at boot without a login. If the
  system does not allow that, the script says so and prints the `sudo` command.
- The worker updates itself from stable releases.
- It listens on `127.0.0.1:8765` only (`--port` changes the port). Add
  `--tailscale` to publish it at a `wss://` address your other devices can reach;
  the prerequisites are those of
  [deploying over SSH](#deploying-a-worker-over-ssh).
- To join an existing fleet and inherit its defaults, provider catalog, and
  encrypted vault secrets automatically, pass `--join <sponsor-wss-url> --enroll <loom_join_code>`
  (generated via Settings → Workers or `loom-cli fleet enroll-worker`). The
  installer runs a one-shot `loom-server --join ... --enroll ... --advertise ... --join-only`
  handshake before writing the systemd unit so the enrollment code never lands
  in `loom-server.service`, and configures `--advertise wss://<machine>.<tailnet>.ts.net/ws`.
- Pair phones, browsers, desktops, and CLIs once for the whole fleet using a
  single-use `#join=<seeds>&enroll=loom_pair_...` link or QR code (`loom-cli fleet pair-device`
  / `loom-cli pair <link>` or Settings → Workers → Pair a device). Every client
  keeps one per-device `loom_dev_...` token and cached failover worker URLs.
- It is the same layout as deploying over SSH, so either can upgrade what the
  other installed.
- It refuses to replace a worker the desktop app installed on that machine.
- Run it again to upgrade. `--service --uninstall` removes the service and
  keeps the token and state.

## Deploying a worker over SSH

SSH is only how a worker gets onto a machine. Clients then reach it at a
`wss://` address on your tailnet, through [Tailscale](https://tailscale.com),
and SSH is not used again.

Once, on the worker machine and on each device that connects to it:

1. [Install Tailscale](https://tailscale.com/download) and sign in to the same
   tailnet. On the worker machine, use `sudo tailscale up --operator=$USER` so
   your user can publish the worker without root.
2. Enable HTTPS certificates for the tailnet in the
   [admin console](https://console.tailscale.com/admin/dns). This publishes your
   machine names in public certificate logs.

Then enter `ssh://user@host` (or `ssh://user@host:2222`) in the desktop client,
in Settings, Workers. From a source checkout:

```sh
cargo run -p loom-shell --bin loom -- --ssh-worker user@host      # deploy; prints the address and token
cargo run -p loom-shell --bin loom -- --ssh-remove user@host      # uninstall (keeps the token and state)
```

`--ssh-identity <path>` and `--ssh-jump <host>` map to `ssh -i` and `ssh -J`;
`--delete-data` also deletes the token and state when removing.

What happens, using only the system `ssh`:

1. `uname -sm` picks the release platform (Linux x86_64 or aarch64, or Apple silicon macOS).
2. Tailscale is checked first, so a machine that cannot be published is left
   unchanged.
3. The client downloads the `loom-server` release that matches its own version,
   checks it against `SHA256SUMS`, and uploads it to `~/.loom/server/<tag>/`.
4. `~/.loom/token` (mode `0600`) is created when absent and read back; the
   client keeps it in its credential store.
5. The worker starts bound to `127.0.0.1:8765`, with its state in
   `~/.loom/state.db`. It is a systemd user unit (`loom-server.service`, with
   linger enabled so it survives logout and reboot) when the host has a user
   systemd, and a detached process otherwise; a detached worker does not
   survive a reboot.
6. `tailscale serve` publishes it at `wss://<machine>.<tailnet>.ts.net/ws`. This
   survives a reboot. Only devices on your tailnet can reach it; nothing is
   exposed to the internet. A machine already serving something else on port
   443 is left alone.

The client saves that address like any other worker. A browser uses the same
one: `https://bearmuckle.github.io/loom/?remote=wss://<machine>.<tailnet>.ts.net/ws`.

Running it again upgrades the worker and keeps the token and state. `ssh` runs
in `BatchMode` and never prompts: run `ssh host` once to trust the host key, and
load the key into `ssh-agent`. Set `LOOM_SSH_BINARY` to use another `ssh`.

## Shared sessions and GitHub sign-in

A worker can be shared by more than one person. People sign in with their own
GitHub account instead of receiving a bearer token from the operator. A
successful sign-in makes the worker issue that person a revocable credential of
their own, so a later connection authenticates as them without another device
flow. Operator bearer tokens remain, but only for headless clients such as
scripts and CI.

- Sign-in is on by default: an upgrade without a credential becomes a
  pre-login connection, and any GitHub account may sign in and then start with
  no session access until an owner grants a role. `loom-server
  --allow-github-login <login>` (repeatable, matched case-insensitively) narrows
  who may sign in at all, which is what a worker reachable from an untrusted
  network wants. `--no-github-sign-in` turns sign-in off, so every client must
  present an operator bearer token.
- A person who signed in holds no authority over the worker itself: authorizing
  GitHub repository access, setting the write grant for pushes and pull
  requests, and managing provider credentials are refused for them, as those
  are shared by everyone on the worker. `--admin-login <login>` (repeatable,
  matched case-insensitively) names the GitHub logins that administer the
  worker; a connection signed in as one of them may do these things, as an
  operator token may. Without it, only an operator-token connection can. For a
  service installed with `install.sh --service`, add the flag to `ExecStart` in
  `~/.config/systemd/user/loom-server.service` and restart it.
- The startup log names whether sign-in is enabled, how many logins are
  allowed (or that any GitHub account may), and where the OAuth client id came
  from. Using the embedded client id logs a warning as well.
- `--github-oauth-client-id <id>` selects the OAuth app the device flow uses.
  Without it the worker uses the public GitHub CLI client id compiled into
  `loom-providers`, which works without registering anything but is shared by
  every deployment.
- The driver of a sign-in is a GitHub OAuth app with the device flow enabled. To
  use your own, create one under *Settings → Developer settings → OAuth Apps*,
  enable device flow, and pass its client id; no client secret is needed or
  stored. The flow asks only for the `read:user` scope.
- The resulting GitHub token is read once to obtain the account's numeric id and
  login, and is then dropped. It is never stored as a provider credential, and a
  provider credential is still configured separately (an operator's
  `ConfigureGitHubCopilot`, or a person's own `StartGitHubCopilotLogin`). A
  provider device login asks for `read:user` as well, so when it completes on a
  connection that has no person, the worker binds that account too: the existing
  GitHub sign-in in Providers is also the worker sign-in for a token connection.
- A signed-in person holds no session access until an owner grants a role, so
  sharing a worker does not share its sessions. The exception is an operator
  connection: when the connection that signs in also holds an unrestricted
  operator token, the token keeps deciding what the connection may do, and the
  GitHub identity is attribution on top of it. The worker also gives that
  person the owner role on every session that has no owner, so a later personal
  connection continues to reach them. Such a token already reaches every
  session, so the ownership follows it instead of granting more. A session that
  already has an owner is unchanged, and a pre-login connection adopts nothing
  because it holds no token to follow.

### Signing in from a client

A client signs in on the connection it already has, and keeps the credential the
worker issues for later connections. An operator token is the credential the
operator hands out; the personal one is minted by the worker and never
distributed out of band.

1. Open Settings → Workers, enter the worker URL (for example
   `ws://127.0.0.1:8765/ws`), and leave the access token empty. An empty token
   sends no credential at all: the native client omits the `Authorization`
   header and the browser client offers no `loom.bearer.` subprotocol.
2. Select Connect. The worker accepts the upgrade as a pre-login connection,
   which may only negotiate, read worker status and its own identity, and sign
   in. The client shows a sign-in prompt where the composer would be, and the
   roster, credential, and run controls stay disabled.
3. Select Sign in with GitHub from the composer prompt (or from the People
   tab) and complete the device flow. The pane shows the user code and the
   verification URL and polls the worker until the account is bound. A refused
   or expired sign-in is reported in the pane with the worker's reason. A
   connection that already holds an access token is not asked to sign in: its
   token is the credential, and it keeps operator authority even if it signs in
   for attribution.
4. The worker binds the GitHub account to the connection and issues the person a
   revocable credential of their own, returning it once on the poll that reports
   the sign-in. The client then loads the workspaces, sessions, and roster it
   was refused while pre-login, and the signed-in login appears in the session
   header and the People tab. Signing in is what puts a person in the roster; an
   owner still grants the role. When the client connected with an unrestricted
   operator token, the worker also makes the person the owner of every session
   that has no owner, before it reports the sign-in, so that client's refresh
   already shows the sessions it owns. The client remembers the person per
   worker and resumes them on a later connection with the same operator token,
   so a client restart shows them online without another device flow.
5. The client keeps that credential per worker and presents it as the bearer
   credential on the next connection, which the worker binds to the same person
   under that person's session roles. A reload or a restart therefore signs in
   again without a device flow. The credential is a bearer secret, so the client
   sends it only over `wss://` or a loopback `ws://` connection and stores it
   owner-only; a worker that no longer honours it (after a sign-out elsewhere or
   a reset database) makes the client forget it and fall back to the sign-in
   prompt. The worker keeps the eight most recent credentials per person and
   revokes the oldest beyond that, so a client that never signs out cannot grow
   the store without bound.
6. Select Sign out to end the binding. The person leaves the roster of every
   session they could see, the credential the sign-in issued is revoked and its
   stored row deleted, and a connection accepted without a credential returns to
   the sign-in prompt. An operator connection keeps its authority. Select
   Re-authenticate to replace the bound account: the client signs out, then
   starts a fresh device flow, because the worker refuses a second sign-in while
   an identity is bound.

#### Which GitHub flow to use

Three GitHub device flows exist, and the client labels them apart because they
acquire different things:

- **Sign in to this worker** — the sign-in that binds a person to the
  connection. The People tab, the prompt that stands in for the composer, and
  the WORKERS settings row offer it. It grants no repository or model access;
  the person starts read-only until an owner grants a role.
- **Sign in to GitHub Copilot** — Settings → Providers, "GitHub Copilot". It
  gives the worker a GitHub Copilot model-provider credential. It is not a way
  to join the roster: a connection that is waiting for a sign-in is refused the
  provider requests, so the flow cannot complete before someone signs in, and
  the credential belongs to the worker rather than to the person.
- **Authorize GitHub repository access** — Settings → Providers, "GitHub
  repository access". It lets the worker clone, push, and open pull requests
  through the GitHub CLI app. It does not sign the person in to the worker.

A worker sign-in belongs to the person, not to the connection: the credential the
worker issues is what a reload, a reconnect, or a second tab on the same device
presents, so the device flow runs once rather than once per connection. Signing
out revokes that credential, and an operator connection with an unrestricted
token still resumes a remembered identity on its own, as described in step 4
above. A worker that has not been upgraded yet sends no credential, so a client
treats it as absent and falls back to signing in again.

An operator token still behaves exactly as it did: enter it after the URL, and
the connection has unrestricted authority with no person bound. It may also
sign in on top of the token, and the worker refuses a second sign-in while one
identity is bound, so sign out before switching accounts. Signing in on top of
an unrestricted operator token does not narrow the token: the connection keeps
worker-wide access, repository browsing, and provider administration, and the
person is attributed as the author of what it does. The worker also makes that
person the owner of every session that has no owner, so a later personal
connection continues to reach them.

The browser client is configured with `?remote=<url>` and an optional
`&token=<token>`; a URL alone connects unsigned, and the token no longer has to
appear in the query string. Both clients press the same device flow, which needs
a secure connection (`wss://`, or `ws://` on loopback) because the device code
and the resulting identity travel over it.

### Session links

Both clients can open one session directly, so a link can point at a
conversation instead of at whatever the client would otherwise land on. The
session id is the one `loom-cli ls --workspace <workspace-id>` prints for the
session.

- Browser: `https://<host>/?remote=wss://worker.example/ws&session=<session-id>`
- Desktop flag: `loom-ui --remote wss://worker.example/ws --session <session-id>`
- Desktop link: `loom://session/<session-id>`, optionally naming the worker as
  `loom://session/<session-id>?remote=<worker-url>`

The browser client opens the named session once the workspace has loaded. The
desktop client accepts either form: the link arrives as the argument its
launcher entry passes, and maps to the same `--session` and `--remote` fields.
A `remote` value that contains characters the query string reserves, such as
`#` or `&`, has to be percent-encoded.

`packaging/loom.desktop` ships `MimeType=x-scheme-handler/loom;` and
`Exec=loom-ui %u` for the scheme, and the desktop file both the AppImage and the
`.deb` install is the one `xdg-mime` reads. Register the handler once per user:

```sh
xdg-mime default loom-ui.desktop x-scheme-handler/loom
xdg-mime query default x-scheme-handler/loom   # reports loom-ui.desktop
```

An id the worker does not list - one that was archived, deleted, or belongs to
another worker - is reported by name while the client keeps the view it would
have opened anyway. A link never opens an empty workspace.

**A session link carries no token.** Do not add one to either form: these links
are pasted into chats, issues, and tickets, where a token would leak, and the
desktop link refuses a `token` parameter outright. The token belongs where it
already is: the browser client keeps the token it was given in its own storage
and otherwise connects unsigned, `loom-ui` reads `LOOM_TOKEN` or its credential
store, and an operator can enter the token in Settings when it is not stored
anywhere yet.

Egress required for sign-in, from the backend itself:

- `github.com` — the device authorization (`/login/device/code`) and token
  exchange (`/login/oauth/access_token`).
- `api.github.com` — reading the signed-in account (`/user`).

Both are already part of the intended egress for GitHub remote operations, so a
worker that clones or pushes to GitHub needs no new exception. A deployment that
blocks either endpoint keeps working for operator bearer tokens; only interactive
sign-in fails, with the reason surfaced as a failed sign-in status.

## Providers on a headless worker

A worker without a client to open the Providers dialog serves the configured
registry by default: OpenAI, DeepSeek, and GitHub Copilot, with the model names
`LOOM_OPENAI_MODEL` and `LOOM_DEEPSEEK_MODEL` overriding the defaults, plus the
Ollama runtime when `LOOM_OLLAMA_ENDPOINT` is set. The hosted providers appear in
provider listings for setup and only serve requests once a credential is stored.

An OpenAI-compatible gateway is registered from the environment instead:

- `LOOM_OPENAI_ENDPOINT` — the gateway's chat-completions URL. The gateway is
  registered as the `openai-compatible` provider.
- `LOOM_API_KEY` — the gateway's key. It is stored in the worker's credential
  store, `credentials.json` under the Loom config directory (`LOOM_CONFIG_DIR`,
  otherwise `$XDG_CONFIG_HOME/loom` or `$HOME/.config/loom`), and only the
  credential reference reaches a provider summary, a protocol response, or a log
  line.
- `LOOM_MODEL` — the one model the gateway advertises, defaulting to `gpt-6-luna`.

Setting `LOOM_OPENAI_ENDPOINT` without a non-blank `LOOM_API_KEY` refuses the
start with a configuration error that names the missing variable, rather than
running a provider that cannot authenticate. `LOOM_API_KEY` or `LOOM_MODEL`
alone registers nothing. Startup logging and the `/health` endpoint never print
the key; provider summaries carry only the credential reference.

A gateway such as [OpenCode Go](https://opencode.ai/docs/go/) is added at run time
instead, with `loom-cli providers add --id opencode-go --kind
openai-compatible --endpoint
https://opencode.ai/inference/go/openai/v1/chat/completions --model <id>` and then
`loom-cli providers set-key --provider opencode-go --key-file <path>`. Its
requests carry `User-Agent: loom/<version>`, which Go requires instead of a
generic HTTP-library agent, and `x-opencode-session: <loom-session-id>`, which
gives each Loom session one stable upstream conversation.

### Claude Code

A `claude` executable on the worker's `PATH` registers the `claude-code`
provider. `LOOM_CLAUDE_CODE_BINARY` names another binary (a name on `PATH` or a
full path), and setting it to an empty value turns the provider off. Its models
are
`claude-code:default`, `claude-code:sonnet`, `claude-code:opus`, and
`claude-code:fable`. Claude Code is an agent, so it runs its own loop and tools
in the session's working directory and Loom offers it none of its own: Loom's
context assembly and session limits do not apply to it, and delegated project
tools are unavailable. Its text becomes the assistant
reply, and what it does on the way (tool calls, refusals) streams as reasoning,
which is not kept in the transcript. Edits inside the working directory and
read-only commands go ahead. Anything else Claude Code would ask about ends
the turn with a `claude_code_permission` call that Loom's approval policy
judges by the tool it names (command, write, network, or read) and the run
shows in the usual approval prompt. Approving it resumes the CLI, which retries
that exact tool input; rejecting it tells the CLI to continue another way. The
decision is part of the transcript, so it survives a worker restart.

The CLI is the one the operator installed and signed in to (`claude`, as the
account that runs the worker). Loom starts it and never reads, stores, or
forwards that login, and it removes `ANTHROPIC_API_KEY` and
`ANTHROPIC_AUTH_TOKEN` from the child's environment so a key does not move the
usage off the plan. Whether Anthropic's terms allow running a plan through a
program like this is the operator's to check; see the
[legal and compliance page](https://code.claude.com/docs/en/legal-and-compliance).
Each turn starts a `claude -p` process that continues the conversation with
`--resume`; a new run on the same session starts one with a labelled recap of
the earlier messages, because Loom's journal is the record.

### Antigravity

An `agy` (or `antigravity-acp`) executable on the worker's `PATH` registers the
`antigravity` provider. `LOOM_ANTIGRAVITY_BINARY` names another binary,
`LOOM_ANTIGRAVITY_ACP_COMMAND` sets an explicit ACP command line, and an empty
`LOOM_ANTIGRAVITY_BINARY` turns the provider off. It works like Claude Code:
`agy` is an agent that runs its own loop and tools in the session's working
directory (with attached directories passed via `--add-dir`), its text becomes
the reply and its tool calls, plans, and context usage stream into the session.
Permission requests are evaluated against Loom's approval policy: allowed and
denied requests are answered in place on the running ACP process (with
destructive operations still gated), while requests that need confirmation
pause the turn via `claude_code_permission`. Loom drives `agy acp` over the
Agent Client Protocol and keeps one process per session between turns (switching
models in place via `session/set_model`), so an approval is answered on the
running process; after a worker restart the next turn resumes the recorded
`agy` conversation. When the ACP harness advertises HTTP MCP support
(`mcpCapabilities.http`), the worker also exposes Loom's session-scoped project
tools (`delegate_project_task`, `delegate_project_code_task`,
`list_project_children`, `wait_for_project_children`, `review_project_child`,
`integrate_project_child`, `send_project_agent_message`, and
`control_project_child`) over a loopback HTTP MCP server authenticated with a
per-session bearer token, so ACP sessions can drive Loom's full sub-agent and
worktree flow.

`antigravity:default` leaves the model to `agy`. Model discovery
(`loom-cli providers discover --provider antigravity`) queries `agy models`
(falling back to ACP) and lists models as `antigravity:<model>`. Account quota
is read from `agy usage` and reported alongside provider usage limits.

`agy` uses the Google account it is signed in to as the account that runs the
worker, so usage counts against that plan. Sign in once in a terminal on the
worker with `agy acp --login` (override the ACP auth method with
`LOOM_ANTIGRAVITY_AUTH_METHOD` if needed); until then provider health checks
and turns report that sign-in is required. A used-up plan fails the turn as a
rate limit with `agy`'s message. Whether Google's terms allow running a plan
through a program like this is the operator's to check.

The Jev decision model is a separate entry, `decider`, offered beside the chat
providers. It is registered keyless, so provider listings show it for setup and
every Jev surface stays absent until a key resolves. `LOOM_DECIDER_SOURCE`
selects the host: `opencode` (the default) uses
`https://opencode.ai/inference/systemone/v1/systemone` with model `jev-1.13`,
and `typesafe` uses `https://api.typesafe.ai/v1/systemone` with model
`jev-latest`. Store a key for it through the same request Settings → Providers
sends:

```sh
loom-cli providers set-key --provider decider --from-env OPENCODE_API_KEY
```

With a key, a workspace whose `jev.decide_tool` default is on offers the
read-only `decide` tool to its agent runs. The decision model never appears in
`models list`, and `run --model` cannot select it.

`jev.max_decide_calls_per_run` in the workspace config caps how many `decide`
calls one run may send to Jev. It defaults to 50; `0` or an absent key means
the default. A run pins the value when it starts, so a change applies from the
next run. Calls past the cap return a failed tool result and are not sent.

`--providers configured|demo` selects the registry a start serves:

- `configured` (the default) is the registry described above.
- `demo` serves `deterministic/demo` and the local OpenAI-compatible demo model.
  The deterministic model needs no credential and no network access, which is
  what makes it useful for tests and local automation; the OpenAI-compatible
  demo model expects a server on `127.0.0.1:8000`, and the demo registry keeps
  the Ollama entry, which expects a local runtime. The profile is not intended
  for an exposed production worker.

## Where agent commands execute

Loom has no separate command sandbox. An agent command runs as a child process
of the backend, in the same context the backend runs in.

- On a host deployment, which is an unpacked binary or the sample systemd unit,
  a command runs on the host. It runs as the backend account, inherits the
  backend process environment, and starts in the directory the session has
  attached when it has exactly one, and otherwise in the session filesystem
  root.
- In the published container image, the backend and therefore every agent
  command it starts run inside that one container. The container's filesystem,
  users, and network namespace are the boundary; there is no second container
  per command, and the image does not add a sandbox of its own.

The task supervisor starts a task with `Command::new`, resolves the working
directory below the session filesystem root, and does not clear the
environment, so a child process inherits the backend's environment as-is. The
command tool starts its process the same way, and sets no environment of its
own.

A session filesystem root is a path-ownership boundary, not an OS sandbox. It
constrains which paths Loom's own tools may read and write through canonical
path checks and outside-root symlink rejection. It does not restrict what a
spawned process may reach through the filesystem it inherits. See the
[security and trust model](security.md).

## Which account and environment

- The backend runs as one account. The sample systemd unit runs it as the
  dedicated non-root `loom` user and group; the container image creates a
  system `loom` user and starts the backend as that user. `loom-server` does not
  drop privileges, change users, or change groups, either for itself or per
  command.
- The deployment must constrain that account's filesystem permissions. The
  account's reach is the reach of every agent command, because Loom neither
  sandboxes nor re-credentializes a command.
- A command inherits the backend process environment. That includes any
  credential-bearing variable the operator exported for the backend, such as
  `LOOM_API_KEY`, `LOOM_OPENAI_ENDPOINT`, or a repository token placed in the
  environment. Anything visible to the backend process is visible to a command.
  Leaving those variables in place is what keeps an agent command that talks to
  the same gateway working, so a deployment that configures a gateway expects
  its commands to inherit it.
- Loom does not drop privileges per command. There is no per-command user,
  group, capability set, or environment filter. Treat the backend account and
  its environment as the privilege of the agent.

## Persistence and lifecycle

The state root is resolved in this order, and a `loom` subdirectory is appended
to it in every case:

1. `LOOM_STATE_DIR`, used verbatim as the state root.
2. `$XDG_STATE_HOME`.
3. `$HOME/.local/state`.
4. A directory in the system temp folder.

The instance directory lives below that state directory. It is named by
`--instance-name` when one is given, and otherwise by the bind key, which is the
bind address with `:` replaced by `_`, so `127.0.0.1:8765` becomes
`127.0.0.1_8765`. The instance directory and the parent of the default token
file are created with mode `0700`. A bind port of 0 has no stable identity, so
the backend stays in memory and the default token file falls back to
`<state-dir>/token`.

The instance directory holds:

- The state database, `state.db`.
- The bearer token file, `token`, written with mode `0600` and reused on later
  starts.
- The credential file, `state.credentials.json`.
- The session filesystem roots under `state.session-roots`.
- The cached clone mirrors under `state.clone-cache`.
- The owner lock, `state.db.loom-owner.lock`.
- The persistence fail-stop record, `state.db.fail-stop`, which only exists once
  a durable state save failed; see [Persistence fail-stop and
  reopen](#persistence-fail-stop-and-reopen).

An explicit `--persistence` names the database path instead, and the credential
file, session roots, clone cache, and owner lock are then derived from that
path.

Without a mounted volume, the instance directory is the container's writable
layer. `docker rm`, `docker run --rm`, or replacing the image with a newer tag
removes that layer, and with it the database, the workspaces, and the session
roots. A named volume or a bind mount of the state root is what makes them
outlive the container. The image sets `LOOM_STATE_DIR=/var/lib/loom`, so the
path to mount is `/var/lib/loom`.

- Use `--restart unless-stopped` so the backend comes back after a host reboot
  or a crash.
- `--rm` removes the container and its writable layer when it exits. It does
  not remove named volumes, so a mounted state root survives it.
- `--reset-state` wipes a state database this build cannot open and starts
  empty. It is the documented recovery for an incompatible database and has
  nothing to reset on an in-memory instance.
- A second start on the same mounted state root reuses the existing token in
  `token`; it is not regenerated. A generated token is logged as a warning and
  its value is printed only when stdout is a terminal.

### Resource limits, OOM isolation, and idle reclamation

Long-running workers on small VPS hosts enforce several automatic bounds:

- **Child OOM isolation (Linux):** systemd units installed by `scripts/install.sh`
  set `OOMPolicy=continue`, and `loom-server` raises `oom_score_adj` on spawned
  tool commands (`+700`) and external harness subprocesses (`+500`) so the
  kernel reaps runaway child processes without killing `loom-server`.
- **Tool subprocess memory cap:** `LOOM_TOOL_MEMORY_LIMIT_BYTES` (default `2G`
  on Linux via `RLIMIT_AS`, or `0` to disable) bounds per-tool address space.
- **Admission headroom gate:** `LOOM_MIN_AVAILABLE_MEMORY_MB` (or a byte suffix
  like `512M` / `1G`) defers additional concurrent runs while host available
  RAM is below the threshold, reclaiming idle runtimes and subprocesses first.
- **Harness subprocess pool bounds:** warm `agy acp` and `claude` subprocesses
  default to at most 4 kept processes (`LOOM_MAX_KEPT_HARNESS_PROCESSES`,
  capped at 32) and a 10-minute idle TTL; archived/deleted sessions evict their
  subprocesses immediately.
- **Periodic maintenance:** every 15 minutes the worker demotes settled idle
  runs and clean filesystems back to lazy SQLite storage, evicts idle harness
  subprocesses, prunes older installed release directories under `server/`, and
  runs non-blocking SQLite maintenance (`PRAGMA optimize`, passive WAL
  checkpoint, `incremental_vacuum(256)`, `shrink_memory`) with a 16 MiB
  per-connection page cache cap.

An ephemeral deployment, where everything is removed with the container:

```sh
docker run --rm -p 127.0.0.1:8765:8765 \
  ghcr.io/<owner>/loom-server:<tag>
```

A persistent deployment with a named volume:

```sh
docker volume create loom-state
docker run -d --name loom-server --restart unless-stopped \
  -p 127.0.0.1:8765:8765 \
  -v loom-state:/var/lib/loom \
  ghcr.io/<owner>/loom-server:<tag>
```

A persistent deployment with a bind mount, where the token is read from the
state root on the host:

```sh
mkdir -p /srv/loom-state
docker run -d --name loom-server --restart unless-stopped \
  -p 127.0.0.1:8765:8765 \
  -v /srv/loom-state:/var/lib/loom \
  ghcr.io/<owner>/loom-server:<tag>

sudo cat /srv/loom-state/loom/loom-server/token
```

The token can also be read from inside the container:

```sh
docker exec loom-server cat /var/lib/loom/loom/loom-server/token
```

A fixed token avoids reading the generated one, and `--token-file` is preferred
over `--token`, whose value any local user could read from `/proc`. The named
file must already exist and be readable by the backend account, because an
operator-named token file is read and never created:

```sh
docker run -d --name loom-server --restart unless-stopped \
  -p 127.0.0.1:8765:8765 -v loom-state:/var/lib/loom \
  ghcr.io/<owner>/loom-server:<tag> --token-file /run/secrets/loom-token
```

## Archived sessions and retention

Archived sessions stay in durable state until they are deleted. Deleting an
archived session removes its database rows, its filesystem root, and its linked
worktrees; deleting an archived project root removes every descendant session of
that project in one operation. A linked worktree with changes or a lock refuses
deletion unless the caller forces it. The clone cache beside the session roots
is shared and is never deleted with a session.

`--archive-retention <duration>`, or `LOOM_ARCHIVE_RETENTION`, automatically
deletes archived projects once they are older than the duration, measured from
the archive time. It defaults to **7 days**; an absent value keeps that default,
while zero, `off`, and `never` disable it. A duration is `<n><unit>` with unit
`ms`, `s`, `m`, `h`, `d`, or `w`; a bare integer means seconds:

```sh
./loom-server --bind 127.0.0.1:8765 --archive-retention 14d
```

The sweep runs at startup and every 15 minutes. It only considers a fully
archived project tree: a descendant that is not archived or a child task that is
not terminal skips the project. `--archive-retention-force-discard`, or
`LOOM_ARCHIVE_RETENTION_FORCE_DISCARD` (default off), lets the sweep discard
dirty or locked worktrees; without it, the sweep skips such a project, logs the
reason, and retries later. The native desktop client runs the same sweep for the
durable backend it embeds, so a retention policy set from the client acts even
without a separate `loom-server` process.

Change the policy at runtime with `loom-cli retention set`, and read it back
with `loom-cli retention get`; see [the headless
client](headless-client.md#worker-status-and-retention). The command stores the
policy durably for this worker and reports that the next sweep applies it, so a
session that is already archived is removed by that sweep rather than by the
command, and a restart on the same state database without flags keeps the
stored policy. The flags described above remain the startup input that
overrides the stored policy.

## Persistence fail-stop and reopen

A durable state save can fail for a reason that clears on its own, most often a
filesystem that filled up. The backend then latches a persistence fail-stop: it
keeps the last committed state, refuses every durable request with a
`persistence` error, and stops writing. The latch is deliberate. A
request-scoped save can fail after the handler already changed in-memory state,
so the backend must not keep serving from a state the database does not hold,
and the latch does not clear itself.

`/health` answers `503 persistence fail-stop` while the latch is set, and the
standalone server also exits non-zero so a service manager reopens it from the
last committed state: `Restart=on-failure` in the sample unit, or
`--restart unless-stopped` under Docker. The reopened process resumes what was
last written, so only the work of the failed save is lost, and runs resume from
their last checkpoint.

The exit is delayed, and the delay grows with the number of fail-stops recorded
in `state.db.fail-stop` during the past hour: 30 seconds for the first, doubling
up to a five minute cap. A failure that is still present therefore keeps
retrying at a steady rate instead of restarting in a loop that trips the service
manager's start limit and leaves the unit stopped. Recorded fail-stops expire on
their own, so an instance that has been healthy for an hour reopens at the
shortest delay again. A record that cannot be written at all - a full filesystem
is a likely reason - falls back to that shortest delay, which still spaces the
restarts out.

The native shell's `--serve` mode is started by a person rather than by a
supervisor, so it does not exit: it keeps refusing durable requests and reports
`503` on `/health`.

## Network policy

The intended egress for the backend account is DNS, the configured model
provider endpoints, GitHub, and package registries. Loom does not filter
egress: there is no proxy, allow-list, or per-command network restriction in the
backend. Outbound access from the execution context is what the deployment
grants, and restricting it is the operator's boundary.

Git remote operations are bounded and follow the deployment's proxy:

- Every binary sets libgit2's process-wide socket connect and transfer timeouts
  at startup, before its async runtime exists. A remote that cannot be reached
  within 30 seconds, or that stops transferring for 120 seconds, fails with a Git
  error instead of holding the backend thread that issued the operation until the
  operating system's own TCP timeout. The transfer bound is per stalled read or
  write, so a large clone on a slow but working link still finishes. It bounds a
  stalled remote, it does not retry one, and SSH remotes, which libgit2 runs
  through an external `ssh` process, are not covered.
- A clone, fetch, or push auto-detects the proxy from Git configuration
  (`http.<url>.proxy`) and from `http_proxy`, `https_proxy`, and `no_proxy`,
  exactly as the `git` command line does. This is proxy configuration, not an
  egress filter: Loom still does not restrict what the backend may reach.

The listener side is separate from egress:

- The default bind is loopback, `127.0.0.1:8765`.
- A non-loopback bind needs TLS (`--tls-cert` with `--tls-key`) or the explicit
  `--allow-insecure-remote` opt-in, which logs a warning naming the flag that
  permitted the bind.
- One WebSocket frame is limited to 4 MiB per side. `--max-frame-bytes <bytes>`,
  or `LOOM_MAX_FRAME_BYTES`, changes that bound for the listener and for a
  native client that reads the same variable. The protocol has no chunking, so a
  request or response above the limit fails as `payload_too_large` naming the
  request, the received byte size, and the configured limit; a frame that names
  no request closes the connection with the same explanation. Raise the limit
  when a workspace listing, file read, transcript page, or tool result
  legitimately exceeds it.
- A container's network namespace is whatever the runtime gives it, which is
  the `--network` the container was started with.

Approval policy is not an egress filter. Network-classified tool actions
require approval under the default `ApprovalPolicy`, and command actions do
too, so a command that reaches the network is gated by the command decision
rather than by a network check. Auto approve mode allows writes,
commands, and network actions without prompting, so approval gating does not
restrict egress either.

Destructive actions are allowed in both modes, so they are an egress path:
`github_push_branch` and `github_remove_labels` are classified as destructive
and the default policy and auto approve both allow them. An operator who wants
to gate either tool sets the destructive dimension to `RequireApproval` for the
session with the `SetSessionApprovalPolicy` request, which then prompts per
instance, or to `Deny` for a hard refusal; `run_command` stays a command action
so builds and tests keep working under both policies.

A run dominated by read-only inspection repeats the reads the file tools already
perform unapproved: `git log`, `git diff`, `rg`, `cat`. `loom-server
--read-only-commands on`, or `LOOM_READ_ONLY_COMMANDS=on`, moves a `run_command`
call that provably only reads to the read dimension, so it runs without an
approval prompt. The opt-in is off unless an operator asks for it, and it only
moves a call that matches a conservative allowlist (`git` reads, `ls`, `cat`,
`head`, `tail`, `wc`, `rg`, `grep`, `file`, `stat`, `pwd`, `tree`, `du`) with
options that cannot write a file, run another program, or change configuration.
Anything else stays a command: an unlisted program or option, a shell
metacharacter in any argument, a glob, a path that leaves the workspace, or a
malformed call. A value that is not one of `1`/`true`/`yes`/`on` or
`0`/`false`/`no`/`off` fails the start instead of guessing, and the setting is
never persisted, so a restart that does not repeat it returns to the default of
every command prompting. A classified call still runs on its own rather than in
the concurrent read batch, because a command can touch shared state and its
output belongs in model order. Approval is only skipped when the session's read
dimension allows it: a policy that gates reads keeps gating it.

An operator can verify the policy inside the execution context:

```sh
getent hosts github.com
curl -fsS -o /dev/null https://api.github.com/
curl -fsS -o /dev/null https://index.crates.io/config.json
```

The package-registry check targets the crates.io index that Cargo itself uses
rather than the website root: `crates.io` answers `403` to non-browser clients,
which proves reachability but fails `curl -f`.

Run them in the context that executes agent commands, for example with
`docker exec loom-server ...` for a container deployment or as the backend
account on a host. The release pipeline's image smoke test runs these checks in
the published image, so the documented policy is verified against the shipped
image.

## Telling deployments apart in diagnostics

`loom-server --diagnostics` prints one `key: value` line per fact, after a first
line naming the server version, and exits without touching state: it resolves
paths without creating them, opens no database, and never generates a token. A
containerized deployment whose state directory is not on a filesystem of its own
also gets a final `warning:` line, because its workspaces are removed with the
container. It reports:

- `execution-context`: whether the backend runs on a host or in a container.
- `container-runtime`: the container runtime that was detected, when there is
  one.
- `deployment-role`: the role this deployment declares.
- `process-account`: the user the backend process runs as.
- `working-directory`: the backend process working directory.
- `state-root`: the resolved state root.
- `state-directory`: Loom's own state directory below that root.
- `state-persistence`: whether durable state exists or the backend is in
  memory.
- `state-directory-filesystem`: whether the state directory is on a
  filesystem of its own, which is what a mounted volume looks like, or on the
  same filesystem as its parent, which is the container's own writable layer.
  The line reads `separate filesystem`, `same filesystem as its parent`, or
  `unknown` when the comparison cannot be made.
- `instance-directory`: the instance directory for this bind address.
- `state-database`: the state database path, or the in-memory backend.
- `agent-commands`: where agent commands execute.
- `agent-command-environment`: what environment an agent command inherits.
- `bind-address`: the listener bind address.
- `remote-transport`: whether the listener serves `ws://` or `wss://`.
- `remote-exposure`: whether the listener is loopback or reachable beyond it.
- `bearer-token`: the token file path and where the token came from. The value
  is never printed.
- `network-egress`: the egress this deployment intends to allow.

A container is labelled so that a real agent execution container can be told
apart from a one-off smoke test. Containers started from the image carry
`loom.deployment-role=agent-worker`. The release pipeline's server-image smoke
tests run labelled `loom.deployment-role=server-image-smoke-test` and with
`LOOM_DEPLOYMENT_ROLE=server-image-smoke-test` set, so a filter separates them:

```sh
docker ps --filter label=loom.deployment-role=agent-worker
docker ps --filter label=loom.deployment-role=server-image-smoke-test
```

The image health check probes the port from the server's own command line, so an
overridden `--bind` is followed instead of a hardcoded 8765, and an override that
adds `--tls-cert` is probed over HTTPS.

## Operator checklist

1. Pick a host or container deployment deliberately, because it fixes the
   execution context and the privilege of every agent command.
2. Pin the state root to a volume, or to a directory the backend account owns
   on a host, so workspaces, session roots, and the database survive a restart
   or an image replacement.
3. Set the token explicitly, preferably with `--token-file`, or read the
   generated one from the state root and give it only to intended clients.
4. Keep the listener on loopback, or terminate TLS with `--tls-cert` and
   `--tls-key`, and treat `--allow-insecure-remote` as a temporary choice on a
   trusted network.
5. Decide the egress boundary yourself, since Loom does not filter egress.
6. Confirm the deployed context with `loom-server --diagnostics` and re-run the
   verification commands from the network policy section in that context.
