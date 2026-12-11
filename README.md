# Loom

Loom is a remote-first coding-agent environment. A Rust backend owns agent
sessions, tool execution, workspace state, and model integrations; a GPUI client
runs natively or in the browser and attaches to a local or remote backend.

Loom is pre-1.0, so interfaces, configuration, and on-disk state can still
change between releases. Review the [security and trust model](docs/security.md)
before using it with sensitive data or exposing it beyond a trusted boundary.

Try the deterministic demo, which needs no provider or backend:
https://bearmuckle.github.io/loom/?demo=true

## What you get

- One GPUI client for native desktop and the browser.
- Backend-owned sessions that survive disconnects, reconnects, and restarts.
- Approval-gated tools with workspace, diff, and task review.
- Providers: OpenAI, DeepSeek, OpenAI-compatible endpoints, Ollama, and GitHub
  Copilot login.
- Coordinated child agents on isolated worktrees.
- A durable project goal, set or read with `/goal`, that the project manager is
  told on every run.

## Build and run

Install Rust 1.100 or newer. On Linux, the native UI also needs the system
packages listed in [CI](.github/workflows/ci.yml).

```sh
cargo run -p loom-ui
```

Loom uses the directory you launch it from. Point it at another project with
`--project PATH`:

```sh
cargo run -p loom-ui -- --project /path/to/project
```

The first launch shows a worker setup screen. "Install a worker on this
machine" downloads the latest `loom-server` release and runs it as a user
service that also starts at boot; the same screen connects to an existing
worker by URL, or deploys one to `ssh://user@host`. Later launches reconnect to the worker you
chose, and `--remote URL` overrides it. An installed worker updates itself from
a newer stable release when no agent run is active; `--no-auto-update` disables
that.
The desktop client updates itself too and offers a restart; see
[client auto-update](docs/deployment.md#client-auto-update).

For browser development, run `./scripts/dev-wasm.sh`. It needs Trunk and the
`wasm32-unknown-unknown` Rust target, serves both services on loopback, and puts
a development bearer token in the browser URL, so keep it local. Pushes to
`main` publish the browser client to https://bearmuckle.github.io/loom/.

## Run a worker on a server

On a Linux machine with systemd, one command installs a worker that starts at
boot and updates itself, then prints how to connect to it:

```sh
curl -fsSL https://github.com/bearmuckle/loom/releases/latest/download/install.sh | sh -s -- --service --tailscale
```

`--tailscale` gives it a `wss://` address your other devices can reach. From the
desktop client, entering `ssh://user@host` does the same remotely. See
[deployment](docs/deployment.md#deploying-a-worker-over-ssh) for the Tailscale
prerequisites.

## Install from a release

On Linux or macOS, one command installs the latest `loom-server` into
`~/.local/bin`; add `--client` for the desktop client as well:

```sh
curl -fsSL https://github.com/bearmuckle/loom/releases/latest/download/install.sh | sh
curl -fsSL https://github.com/bearmuckle/loom/releases/latest/download/install.sh | sh -s -- --client
```

The script checks every download against the release's `SHA256SUMS`, never
uses `sudo` and never edits a shell profile. `--version`, `--prefix`,
`--dry-run` and `--uninstall` are described by `--help` and in
[deployment](docs/deployment.md#installing-from-a-release).

## Standalone server

Tagged releases and the container image also ship `loom-server`, the backend a
worker runs, as a standalone process. It needs no `--persistence` path or
token: it generates a bearer token in its instance directory and keeps durable
state below the state root, so a stable bind address resumes where it left off.

```sh
tar -xzf loom-server-<tag>-linux-x86_64.tar.gz && chmod +x loom-server
./loom-server --bind 127.0.0.1:8765
```

A non-loopback listener requires TLS (`--tls-cert` and `--tls-key`) or the
explicit `--allow-insecure-remote` opt-in. See [deployment](docs/deployment.md)
for the state layout, token handling, retention, TLS, egress, and the container
image:

```sh
docker run --rm -p 127.0.0.1:8765:8765 ghcr.io/<owner>/loom-server:<tag>
```

`--archive-retention <duration>` (or `LOOM_ARCHIVE_RETENTION`), with
`--archive-retention-force-discard`, sets a startup default that overrides the
policy stored in the worker's durable state and is stored in turn: a worker
started without the flag resumes the policy it stored, and a client can change
the window and the force-discard switch at runtime through
`SetArchiveRetentionPolicy`. Retention is disabled when no flag, variable, or
stored policy enables it. Archived sub-agent sessions have their own window,
`--archive-retention-sub-agent <duration>` (or `LOOM_ARCHIVE_RETENTION_SUB_AGENT`),
defaulting to 10 minutes, applied even when general retention is off.
[deployment](docs/deployment.md) documents the
duration syntax and the sweep.

Each session builds into its own Cargo target directory beside the worker's
state, never inside the checkout, and that cache is bounded instead of left to
the person to reclaim. `LOOM_BUILD_CACHE_MAX_BYTES` caps the whole cache (20 GiB
by default, with a `K`, `M`, `G` or `T` suffix accepted) and
`LOOM_BUILD_CACHE_MAX_IDLE_DAYS` drops a session's cache after that many days
without a write (14 by default). A session's cache is also removed when it is
archived or deleted. Agent builds run without debug info and without incremental
state, so a target directory stays small; the sweep also runs on the
archive-retention schedule.

## Headless client

`loom-cli` is the headless client of the versioned protocol, built by the
`loom-cli` package. It reads a worker and, with `run`,
starts one agent run; it embeds no backend and opens no database. See
[the headless client guide](docs/headless-client.md) for its verbs, output
contract, exit codes, resume behaviour, and cursor file.

## Providers

Configure OpenAI, DeepSeek, or GitHub Copilot in the Providers dialog; the
default models are `gpt-6-luna` and `deepseek-flash`, overridable with
`LOOM_OPENAI_MODEL` and `LOOM_DEEPSEEK_MODEL`.

A headless worker has no Providers dialog, so it can be given an
OpenAI-compatible gateway through the environment: `LOOM_OPENAI_ENDPOINT` is the
gateway's chat-completions URL, `LOOM_API_KEY` its key, and the optional
`LOOM_MODEL` the one model it advertises (default `gpt-6-luna`). The gateway is
registered as the `openai-compatible` provider. A set `LOOM_OPENAI_ENDPOINT`
without a non-blank `LOOM_API_KEY` is refused at startup instead of starting a
provider that cannot authenticate, and `LOOM_API_KEY` or `LOOM_MODEL` alone
change nothing.

API keys are stored in Loom's credential files, written with mode 0600: the
environment gateway key in `credentials.json` under the Loom config directory
(`LOOM_CONFIG_DIR`, otherwise `$XDG_CONFIG_HOME/loom` or `$HOME/.config/loom`); a key
entered in the Providers dialog is stored beside a persistent state database.
Provider listings carry only the credential reference, never the key, and no log
line prints it. Treat keys as sensitive and note that state storage is not an
encrypted vault.

`loom-server --providers demo` serves the `deterministic/demo` model and the local
OpenAI-compatible demo model instead of the configured registry, so tests and
local automation can drive a run without any provider credential or network
access.

## Documentation

- [Architecture](docs/architecture.md)
- [Deployment](docs/deployment.md)
- [Headless client](docs/headless-client.md)
- [Security and trust model](docs/security.md)
- [Product scope](docs/product.md)
- [Protocol](docs/protocol.md)

## Development

Run the full Rust check suite with `./scripts/ci-check.sh`. To check formatting
on every commit, point Git at the bundled hooks:

```sh
git config core.hooksPath .githooks
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the workflow. Report security issues
privately per [SECURITY.md](SECURITY.md).

## License

Individual crates declare their license in their `Cargo.toml`. The reusable core
crates are GPL-3.0-only; `loom-protocol` and `loom-server` are AGPL-3.0-only.
The `loom-ui` and `loom-cli` applications depend on the AGPL-licensed protocol,
so Loom application distributions are offered under AGPL-3.0-only. See
[LICENSES.md](LICENSES.md) and [COPYRIGHT](COPYRIGHT) for details.
