pub(crate) const HELP: &str = r#"Usage: loom-cli <verb> [flags]

Verbs:
  doctor                            report the negotiated protocol,
                                    capabilities, participant and worker node
  node                              report the worker node's id, name, and
                                    health
  whoami                            report this connection's participant
  ls [--workspace <id>] [--archived]
                                    list workspaces, or one workspace's sessions
  get <session-id> [--metadata]     show one session, and its active run
  events --session <id> [--after <seq>] [--cursor-file <path>] [--follow]
         [--timeout <seconds>] [--format text|jsonl] [--max-bytes <n>]
                                    print a session's events, optionally
                                    following for new ones; --timeout bounds
                                    the follow and is exit 4 when it elapses
  peek --session <id> [--lines <n>] [--format text|jsonl] [--max-bytes <n>]
                                    print the newest events of a session
  run --workspace <id> (--task <text> | --task-file <path>) [--name <name>]
      [--model <id>] [--repo <source> [--revision <rev>] [--path <path>]]
      [--as-directory <path> [--path <path>]]
      [--approval-policy default|auto] [--request-id <uuid>] [--new]
      [--project <session-id>]
      [--child-model <id>] [--child-model-for <kind>=<id>]...
                                    reuse the workspace's session named
                                    --name, or create it, attach the inputs
                                    to a session this run created, and start
                                    one agent run without waiting for it;
                                    without --model the first credentialed
                                    provider's default model is started;
                                    --project creates the session as a sub
                                    project of that project root;
                                    --child-model and --child-model-for set
                                    the models its delegated children use
  send --run <id> --text <text> [--request-id <uuid>]
                                    direct the active run and print its state
  answer --run <id> --text <text> [--request-id <uuid>]
                                    answer the question the run waits on
  approve --run <id> --tool-call <id> [--request-id <uuid>]
                                    approve the blocked tool call
  deny --run <id> --tool-call <id> [--reason <text>] [--request-id <uuid>]
                                    deny the blocked tool call
  stop --run <id> [--session <id> --archive] [--retry-on-conflict]
       [--request-id <uuid>]
                                    interrupt a run, and optionally archive
                                    its session afterwards
  wait --session <id> [--until blocked|terminal] [--timeout <seconds>]
                                    poll until the run blocks or reaches a
                                    terminal state; always time-bounded, and
                                    a terminal state is exit 0 whatever the
                                    run outcome
  status --session <id> [--format text|verb] [--tree]
                                    report the session and its latest run;
                                    --format verb prints one declaration line
                                    and --tree adds the project projection
  liveness --session <id>           report alive, dead, gone, or unknown
  result --session <id> [--task <id>]
                                    report branch, head, diffstat, changed
                                    paths, and task evidence
  retention get                     report the worker's archive-retention
                                    policy
  retention set [--window <duration>] [--force-discard <bool>]
                [--sub-agent <duration>]
                                    store a worker-wide archive-retention
                                    policy; the next sweep applies it
  wire dump <frame-file>            render one captured binary frame as JSON,
                                    without a worker
  cache prune [--yes] [--cache-root <path>]
                                    list the per-session build caches of the
                                    connected worker's instance with their
                                    sizes and the state of the session that
                                    owns each one; --yes removes the caches of
                                    archived and of deleted sessions, never
                                    those of a session that still exists
  providers list                    list configured providers and whether
                                    each has a credential; prints no secrets
  providers add --id <id> --kind openai-compatible --endpoint <url>
                [--model <id>]... [--default-model <id>]
                                    register an OpenAI-compatible provider such
                                    as OpenCode Go or OpenCode Zen; the default
                                    model is stored first
  providers remove --id <id>        remove an OpenAI-compatible provider and
                                    the API key stored for it
  providers discover --provider <id>
                                    replace one provider's models with the
                                    catalog its endpoint's /models returns
  models list [--provider <id>]     list the models of the configured
                                    providers and mark one default per
                                    provider; prints no secrets
  providers set-key --provider <id>
            (--from-env <NAME> | --key-file <path>)
                                    store an API key for openai, deepseek, or
                                    an openai-compatible provider
  providers login --provider github-copilot [--no-wait] [--timeout <seconds>]
                                    start the GitHub Copilot device-login flow
                                    on the worker, print the public verification
                                    URL and user code, and poll until finished;
                                    requires wss:// or loopback ws://
  providers login-status --login-id <id>
                                    poll the status of a GitHub Copilot device
                                    login once (pending, configured, or failed)
  jev status [--source opencode|typesafe] [--key-file <path>]
             [--endpoint <url>] [--model <id>]
                                    report whether a Jev key is configured,
                                    where it is read, and which endpoint and
                                    model a call would use; never prints it
  jev ask (--state <text> | --state-file <path>) --question <text>
          (--option <label>[=<when it applies>])... [--source ...]
          [--key-file <path>] [--endpoint <url>] [--model <id>]
                                    ask the decision model one choice
                                    question and print the choice, the
                                    confidence, and the probabilities
  jev triage --session <id> [--apply] [--threshold <0..1>]
             [--request-id <uuid>] [--source ...] [--key-file <path>]
             [--endpoint <url>] [--model <id>]
                                    suggest approve or ask-user for the
                                    approval a session waits on; --apply
                                    approves only a read inside the session
                                    root at or above the threshold
  session archive <session-id> [--yes] [--request-id <uuid>]
                                    archive one session, keeping its
                                    transcript, checkpoints, and every
                                    worktree; --yes is required when the id
                                    is a project root whose archive also
                                    reaches its descendants
  session delete <session-id> [--force] [--yes] [--request-id <uuid>]
                                    delete an archived session, or a project
                                    root with its descendants; --yes is
                                    required for a cascade or with --force
  project get <session-id>          report one project's members and parent
                                    project
  project models get <session-id>   report the models the project's delegated
                                    children run on
  project models set <session-id> [--child-model <id> | --no-child-model]
                     [--child-model-for <kind>=<id>]... [--unset-kind <kind>]...
                     [--clear] [--request-id <uuid>]
                                    change the project's child models; the
                                    id must be the project root
  project tree <session-id>         print the project hierarchy as an
                                    indented tree
  project tasks <session-id>        list the project's delegated tasks
  project children <session-id>     list the direct child agents with their
                                    task, run, and blocking state
  project messages <session-id> [--after <seq>] [--limit <n>]
                                    print a page of the project's agent
                                    messages; --limit is 1..512, default 100
  project send <session-id> (--text <text> | --text-file <path>)
               [--request-id <uuid>]
                                    direct the active run of a delegated
                                    child and print its state
  project child pause|resume|interrupt|cancel <task-id> --session <id>
                [--request-id <uuid>]
                                    control one delegated child task
  project archive <session-id> [--request-id <uuid>]
                                    archive a project root with its idle
                                    members; the id must name such a root
  project delete <session-id> [--force] [--yes] [--request-id <uuid>]
                                    delete a project root and its tree; the
                                    id must name such a root, and --yes is
                                    required
  project migrate <session-id> (--to <url> [--to-token-file <path>]
                [--to-workspace <id>] [--acknowledge-local-state]
                [--keep-source] | --dry-run)
                                    move a project's history to another
                                    worker; working files are not moved
  project worktrees <session-id>    list the checkouts the project's snapshot
                                    records
  project worktree get <session-id> --task <task-id>
                                    report one delegated task's durable
                                    worktree record
  project worktree diff <session-id> --task <task-id>
                                    report the worker's bounded review of one
                                    checkout
  project worktree integrate <session-id> --task <task-id>
      [--expected-parent-revision <rev>] [--request-id <uuid>]
                                    fast-forward the parent with the task's
                                    result revision; a conflict is reported,
                                    never retried
  project worktree cleanup <session-id> --task <task-id>
      (--keep | --remove | --discard) [--yes] [--request-id <uuid>]
                                    keep or remove the checkout of one
                                    delegated task; --discard throws away
                                    uncommitted changes and needs --yes
  delete <session-id> [--force] [--yes] [--request-id <uuid>]
                                    delete an archived session, or a project
                                    root with its descendants; the same
                                    operation as 'session delete'

`run` never prints more than `session <id> <name>` and `run <id> <state>`: it
returns as soon as the worker accepts the run. --repo and --as-directory are
mutually exclusive, --revision applies to --repo only, and --path defaults to
the source's final path component without a trailing `.git`. --as-directory
attaches the folder in place and the run's tools work inside it, so the files
the session writes for that input land in the folder itself. Without --model,
`run` asks the worker for its providers and selects the first provider (in the
order the worker returns them) that has a credential and a known default model,
as `loom:model:v1:["<provider-id>","<model>"]`; when no provider has a
credential it warns on stderr and starts `deterministic/demo`. An explicit
--model always wins. A session is only attached to when this invocation
created it, so replaying a command with the same --request-id neither
duplicates an attachment nor fails on one that exists. --request-id is the
idempotency key of the run start alone: the same id
is answered from the worker's durable cache with the same run, while the other
mutations of the verb use fresh ids. On a session this invocation creates,
--approval-policy (default when absent) is pinned before the run starts; on a
reused session it is only changed when the flag is given, so a plain run does
not overwrite a policy a person set. --project <session-id> names a project
root of the workspace: the session is then reused only among that project's
sub projects, is created as a sub project of it (listed beneath it in
loom-ui), inherits its folders and repositories unless --repo or
--as-directory names the input instead, and `run` prints a third line,
`parent <project-id>`.

`status --tree` reports the project the session belongs to as well: one line
per agent, delegated task, and worktree, the conflict paths of a worktree, and
one `decision` line per agent waiting on an approval or a question. The
requested session's pending decision appears once, as a `decision` line,
instead of the plain `pending` line. The project verdict is derived by this
client from the agent states, in the order blocked, paused, working, failed,
done, and archived only when every agent is archived. `--tree` reports several
text lines, so it refuses `--format verb`.

`send`, `answer`, `approve`, and `deny` read the run revision, act against
it, and retry once after a conflict, because their intent is idempotent.
`project send` reads one `Project/GetProjectSnapshotForSession`, requires the
session to be the target of a task in it, reads the session metadata for the
child's active run, and then directs that run with the same rules as `send`.
`stop` refuses a conflict unless --retry-on-conflict is given, so a stale
revision cannot interrupt a run whose state the caller has not seen.

`--request-id` on `run`, `send`, `project send`, `answer`, `approve`, `deny`,
`stop`, `delete`, `session archive`, `session delete`, `project archive`,
`project delete`, `project child`, `project worktree integrate`, and `project
worktree cleanup` is the idempotency key of that verb's own mutation: a request
the worker has already answered under that id is answered from its durable
cache instead of acting a second time, so a repeated archive, deletion,
integration, or cleanup is applied once, and the --json envelope then reports
`replayed: true`. The key covers the mutation alone.
Reads are never keyed: `send`, `answer`, `approve`, `deny`, and `stop` read the
run revision first and keep a fresh id for that read, so a repeated command
whose run has since moved is refused as a conflict that names the key rather
than replayed, and the mutation is still never applied twice. `stop --archive`
archives the session under an id derived from the key, so a replay does not
archive twice. The lifecycle verbs key the archive, deletion, integration, or
cleanup request while their project snapshot pre-read keeps a fresh id, so a
repeated `session delete` is answered from the cache even though the session is
gone.
Reusing one key for a different mutation is refused the same way. A verb
without the flag, and any verb that does not take it such as `wait` or `ls`,
behaves exactly as before.

`run --new` always creates a session and never lists or matches one by name.
A session name is a label, not an identity: a repeated --new can produce a
second session with an existing name, so pass a unique --name when the name is
meant to be a handle.

A <session-id> may be a full id or any unique prefix of one, such as the first
eight characters `loom-cli ls --workspace <id>` prints: `loom-cli status
--session 08bb3935` reports the one session whose id starts that way, and
`--session 08BB3935` and `--session 08bb3935-` name the same session. A prefix
that matches several sessions is a usage error (exit 2) that lists them, and
one that matches none is `not_found` (exit 5) as an unknown full id is, so a
short id never acts on a session the caller did not name. Every session input
accepts one: the <session-id> positionals of `get`, `delete`, `session
archive`, `session delete`, and the `project` verbs, and the --session, --project,
and --archive flags. A full id is sent as it is and lists nothing; a prefix
resolves by listing the workspaces and their sessions, so a scoped token needs
`read_agent_session` for it and full ids keep working without it.

`events` never reprints an event at or below its cursor. A snapshot that cannot
carry every event between the cursor and its window (the worker bounds it to
the newest side) prints the window, reports the missing range as `gap` on
stderr and in the --json envelope, and resumes at the head; those older events
are no longer retrievable through this verb. --json with --follow collects
every followed event in one envelope, so prefer --format jsonl for a long
follow.

`delete` is explicit and irreversible: there is no interactive prompt in a
headless client, so the session id is the confirmation. The worker refuses a
session that is not archived unless it is a project root, and archiving is
terminal, so nothing restores a deleted session. --yes is required when the
command would remove more than one session (a project root cascades) and
whenever --force is given: --force discards dirty or locked worktrees that
would otherwise refuse the deletion. `delete` and `session delete` are the same
operation; `session archive`, `session delete`, and `project worktree cleanup`
are separate: archiving keeps every checkout, and only an explicit cleanup
disposition removes one.

`project archive` and `project delete` are the project-scoped spellings of the
same requests. Their id must name a project root that owns another live member
or a delegated task, so a mistyped or plain session id is refused as a usage
error instead of quietly acting on one session. `session archive` accepts any
session, and asks for --yes when the id is a project root whose archive reaches
its descendants, so the blast radius of every command is one explicit decision.
`project worktree cleanup` keeps (--keep) or removes (--remove, --discard) the
checkout recorded for one delegated task, resolving its project and manager
from the worker's project snapshot. --remove refuses a checkout that holds
changes; only --discard, with --yes, throws them away.

Every `project` read is addressed by the id of any project member session; a
project root's session id is also its project id. All of them are reads and
negotiate no mutating capability, so a read-only-scoped token can run them.
Message history is read-only as well: there is no agent message verb, because
an agent-attributed message is reserved for the server-bound agent tool.
`project send` is a direction to the addressed child's active run with exactly
the rules of `send --run`, and it is not a durable project message: it reads
the child's session metadata for the run, then sends
`Collaboration/DirectAgent`. `project child` names the task id the project
snapshot reports and sends the server-owned task's requester as the manager, so
no flag can supply one. An unknown session is `not_found` (exit 5), and so is a
task id the project does not name. A child whose session carries no active run
is `invalid_state` (exit 5) and no direction is sent.

`--request-id` keys the mutation of `project send` and `project child` and not
their pre-reads: a repeated id is answered from the worker's durable cache
instead of directing or controlling twice, and the `--json` envelope then
reports `replayed: true`. The project snapshot read, the session metadata read,
and the run revision read always keep fresh ids.

`jev` is the supervision helper of this client alone: it calls a decision model
directly, not through the worker, and no core crate knows it exists.
`jev status` and `jev ask` are local, so they need neither a worker nor a
`--token-file`; `jev triage` reads one session's pending approval from the
worker and always prints a suggestion. The key is read from `--key-file`, else
`~/.config/loom/typesafe.key` or `~/.config/loom/opencode.key` by source, and is
never printed, stored in a parsed command, or included in an error. `--source`
selects the endpoint and model (`typesafe` is `jev-latest` at
https://api.typesafe.ai/v1/systemone, `opencode` is `jev-1.13-free` at
https://opencode.ai/inference/systemone/v1/systemone); without it the first
source whose default key file exists wins, typesafe first. `--endpoint` and
`--model` override them. Every call sends `User-Agent: loom-cli/<version>`.

`jev triage --session <id>` suggests a verdict, and `--apply` is the only way it
acts: it approves the pending tool call only when the suggested verdict is
`approve`, its confidence is at or above `--threshold` (0.9 by default), the
call is one of the read tools (`read_file`, `list_files`, `search_text`,
`glob`), and every path argument resolves inside the session root the worker
reports. Anything else is reported as a skip and nothing is approved. A
suggestion is always advisory: it is this client's reading of one model answer
and never a substitute for `approve`.

`cache prune` is the repair tool for the build output agents leave behind. Each
session's build output lives outside its checkout in
`<state dir>/<host>_<port>/state.build-cache/<session-id>`, so archiving or
deleting a session reclaims it and a start sweeps the caches of sessions that no
longer exist. `cache prune` lists what is still there, with the size of each
cache and the state the worker reports for the session that owns it, and never
removes anything without `--yes`. Even with `--yes` it only removes a cache
whose session is archived or gone: a cache of a living session is listed and
kept, because that session may still be building, an entry the worker's catalog
knows nothing about is only removed while its name is a session id, and an
entry whose session the worker refuses to report is kept because its state is
unknown. The worker is asked about each session by id, and is the authority on
the states, so the verb needs a reachable worker even though it reads the
directory itself. The directory is
derived from the connected URL exactly like the default token file, which is
what lets the verb find the instance of a worker on this machine;
`--cache-root <path>` names the directory instead, and is required when the
worker is not a loopback address, because then the caches are not on this
machine at a path this client can derive.

Global flags, accepted anywhere as --flag value or --flag=value:
  --connect <url>             worker WebSocket URL (fallback LOOM_URL, then
                              ws://127.0.0.1:8765/ws)
  --token-file <path>         file holding the bearer token (fallback
                              LOOM_TOKEN_FILE, then <state dir>/<host>_<port>
                              /token derived from the connected URL); a
                              leading ~/ is expanded with HOME
  --ca-file <pem>             also trust this PEM certificate
  --allow-insecure-remote     accept plaintext ws:// to a non-loopback host
  --max-frame-bytes <n>       transport frame size limit
  --json                      print exactly one JSON envelope on stdout
  --help, -h                  print this help, or one verb's page when the
                              line names a verb, as in 'loom-cli run --help'

The token is read from a file only: --token is rejected, because a token on a
command line is visible to every process on the node. A provider API key is
read from the environment or a file only: --key is rejected for the same
reason.

`providers add` registers an OpenAI-compatible gateway the worker did not seed,
which is how a headless node reaches OpenCode Go or OpenCode Zen. The models
keep the order given and `--default-model` is moved to the front, because that
first model is the one `run` starts when it derives a model from the worker.
Add the provider first, then store its key with `providers set-key`; a provider
without a key is not restored after a worker restart. Go and Zen may share one
key, which is stored once per provider id. `providers discover` replaces the
models with the endpoint's own `/models` catalog, and `providers remove` drops
the provider and its stored key. A built-in provider (openai, deepseek,
ollama, github-copilot, deterministic) can be neither redefined nor removed.
`github-copilot` is not api-key-configurable: sign in with `providers login
--provider github-copilot` (and poll separately with `--no-wait` and
`providers login-status --login-id <id>`), which runs the device flow on the
worker over a secure connection (`wss://` or loopback `ws://`;
`--allow-insecure-remote` never overrides this check) and never handles a token
on the client.

Exit codes: 0 ok, 1 internal, 2 usage, 3 blocked, 4 timeout, 5 not found or
gone, 6 protocol or auth mismatch, 7 transport unreachable.
"#;

/// The per-verb help pages, keyed by the words that name the verb.
///
/// A page prints only its own usage, its flags, and a few copy-pasteable
/// examples, so a caller who knows the verb does not have to read the whole
/// manual. A bare `--help`, and a verb the table does not know, keep the global
/// manual in [`HELP`]. The table is static text: it is the contract a reader
/// copies from, not a second parser.
const VERB_HELP: &[(&str, &str)] = &[
    (
        "doctor",
        r#"Usage: loom-cli doctor

Report the negotiated protocol, the granted capability intersection, the
participant this connection acts as, and the worker node.

Flags:
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli doctor
  loom-cli doctor --json
"#,
    ),
    (
        "node",
        r#"Usage: loom-cli node

Report the worker node's id, name, online flag, capabilities, and health.

Flags:
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli node
  loom-cli node --json
"#,
    ),
    (
        "whoami",
        r#"Usage: loom-cli whoami

Report the participant this connection acts as: the person the token belongs
to, or {"kind":"operator"} for an operator token.

Flags:
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli whoami
  loom-cli whoami --json
"#,
    ),
    (
        "ls",
        r#"Usage: loom-cli ls [--workspace <id>] [--archived]

List every workspace, or the sessions of one workspace.

Flags:
  --workspace <id>            list that workspace's sessions instead
  --archived                  include archived sessions
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli ls
  loom-cli ls --workspace <workspace-id> --archived
  loom-cli ls --json
"#,
    ),
    (
        "get",
        r#"Usage: loom-cli get <session-id> [--metadata]

Show one session, and with --metadata its active run. A unique prefix of an id
is enough, as in 'loom-cli get 08bb3935'.

Flags:
  --metadata                  also read the session's active run
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli get <session-id>
  loom-cli get 08bb3935
  loom-cli get <session-id> --metadata --json
"#,
    ),
    (
        "events",
        r#"Usage: loom-cli events --session <id> [--after <seq>] [--cursor-file <path>]
                        [--follow] [--timeout <seconds>]
                        [--format text|jsonl] [--max-bytes <n>]

Print a session's events, optionally following for new ones.

Flags:
  --session <id>              the session whose journal to read (required)
  --after <seq>               resume after that event sequence
  --cursor-file <path>        resume from, and persist, the cursor file
  --follow                    keep reading until the run completes
  --timeout <seconds>         bound the follow; exit 4 when it elapses
  --format text|jsonl         one text line or one JSON object per event
  --max-bytes <n>             byte budget of one rendered payload
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli events --session <session-id>
  loom-cli events --session <session-id> --cursor-file .loom-cursor --follow
  loom-cli events --session <session-id> --follow --timeout 60 --format jsonl
"#,
    ),
    (
        "peek",
        r#"Usage: loom-cli peek --session <id> [--lines <n>] [--format text|jsonl]
                     [--max-bytes <n>]

Print the newest events of a session, without following it.

Each text line is <seq> <time> <kind> <body>. <time> is the time the event
records for itself when it records one (activities and run start/completion) and
the time this read saw it otherwise, as RFC 3339 UTC with milliseconds.

Flags:
  --session <id>              the session to read (required)
  --lines <n>                 how many events to ask for (200 by default)
  --format text|jsonl         one text line or one JSON object per event
  --max-bytes <n>             byte budget of one rendered payload
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli peek --session <session-id>
  loom-cli peek --session <session-id> --lines 40 --json
"#,
    ),
    (
        "run",
        r#"Usage: loom-cli run --workspace <id> (--task <text> | --task-file <path>)
                      [--name <name>] [--model <id>]
                      [--repo <source> [--revision <rev>] [--path <path>]]
                      [--as-directory <path> [--path <path>]]
                      [--approval-policy default|auto] [--request-id <uuid>] [--new]
                      [--project <session-id>]

                      [--child-model <id>] [--child-model-for <kind>=<id>]...

Reuse the workspace's session named --name, or create it, attach the inputs to
a session this run created, and start one agent run without waiting for it.
Without --model, the first provider that has a credential and a known default
model is started; when there is none, 'deterministic/demo' is started and a
warning is printed on stderr.

--as-directory attaches a local folder in place as the session's input and makes
it the agent's working directory, so the files the run writes for that input
land in the folder instead of in the worker's private session storage; --path
names the session path the same folder is also reachable at.

With --project, the session belongs to that project instead of being a project
of its own. The id must be a live project root in --workspace (the id
`status --tree` prints on its `project` line); an agent of a project, an
archived session, or a session of another workspace is refused. --name is then
reused only among that project's sub projects, --new always creates a new sub
project, and a sub project this run creates inherits the project's folders and
repositories, the way loom-ui's "New sub project" does, unless --repo or
--as-directory names its input instead. A source that cannot be inherited is a
warning on stderr, not a failure. The output gains a third line,
`parent <project-id>`, and --json reports `project.parent_id`.

--model is the model of this run: a bare model id, `provider/model` (such
as opencode-go/gpt-6-luna), or a `loom:model:v1:` selector. A bare id two
providers offer is still ambiguous and is refused with the selectors that would
resolve it; a `provider/model` that names no configured provider, or a model
that provider does not offer, is refused naming that half. --child-model and
--child-model-for choose the models the run's delegated children use, stored on
the session's project before the run starts: a child of a mapped kind runs on
that kind's model, any other child on --child-model, and without either it
reuses the run's model. They change only the entries they name;
'project models set' edits the rest.

Flags:
  --workspace <id>            the workspace the session belongs to (required)
  --task <text>               the task text
  --task-file <path>          read the task text from a file instead
  --name <name>               reuse or create the session with that name
  --model <id>                the model to start, or provider/model
  --repo <source>             clone a repository into a new session
  --as-directory <path>       the local folder the run works in (new session)
  --revision <rev>            the revision to clone (with --repo)
  --path <path>               where an attached input lands
  --approval-policy <preset>  pin default or auto before the run starts
  --request-id <uuid>         the idempotency key of the run start
  --new                       always create a session
  --project <session-id>      create the session as a sub project of this
                              project root, and reuse only its sub projects
  --child-model <id>          the default model of delegated children
  --child-model-for <k>=<id>  the model of children of kind k; repeatable
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli run --workspace <workspace-id> --task 'fix the failing test'
  loom-cli run --workspace <workspace-id> --project <project-session-id> \
    --name 'cli: run --project' --task-file task.md --new --json
  loom-cli run --workspace <workspace-id> --task 'triage the screenshots' \
    --model deepseek-flash --child-model deepseek-flash \
    --child-model-for vision=<vision-model-id>
  loom-cli run --workspace <workspace-id> --task-file task.md \
    --repo https://github.com/acme/widgets.git --approval-policy auto
  loom-cli run --workspace <workspace-id> --task 'summarise the diff' \
    --model opencode-go/gpt-6-luna --json
  loom-cli run --workspace <workspace-id> --task 'summarise the diff' \
    --model 'loom:model:v1:["deepseek","deepseek-flash"]' --json
"#,
    ),
    (
        "send",
        r#"Usage: loom-cli send --run <id> --text <text> [--request-id <uuid>]

Direct the active run and print its state.

Flags:
  --run <id>                  the run to direct (required)
  --text <text>               the direction to send (required)
  --request-id <uuid>         the idempotency key of the direction
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli send --run <run-id> --text 'prefer the smaller diff'
  loom-cli send --run <run-id> --text 'stop at the first failure' --json
"#,
    ),
    (
        "answer",
        r#"Usage: loom-cli answer --run <id> --text <text> [--request-id <uuid>]

Answer the question the run is waiting on.

Flags:
  --run <id>                  the run to answer (required)
  --text <text>               the answer (required)
  --request-id <uuid>         the idempotency key of the answer
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli answer --run <run-id> --text 'use the existing migration'
  loom-cli answer --run <run-id> --text 'yes, delete the fixture' --json
"#,
    ),
    (
        "approve",
        r#"Usage: loom-cli approve --run <id> --tool-call <id> [--request-id <uuid>]

Approve the tool call that blocked the run.

Flags:
  --run <id>                  the blocked run (required)
  --tool-call <id>            the pending tool call (required)
  --request-id <uuid>         the idempotency key of the approval
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli approve --run <run-id> --tool-call <tool-call-id>
  loom-cli approve --run <run-id> --tool-call <tool-call-id> --json
"#,
    ),
    (
        "deny",
        r#"Usage: loom-cli deny --run <id> --tool-call <id> [--reason <text>]
                    [--request-id <uuid>]

Deny the tool call that blocked the run.

Flags:
  --run <id>                  the blocked run (required)
  --tool-call <id>            the pending tool call (required)
  --reason <text>             why it was denied
  --request-id <uuid>         the idempotency key of the denial
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli deny --run <run-id> --tool-call <tool-call-id>
  loom-cli deny --run <run-id> --tool-call <tool-call-id> --reason 'watch the tests' --json
"#,
    ),
    (
        "stop",
        r#"Usage: loom-cli stop --run <id> [--session <id> --archive]
                    [--retry-on-conflict] [--request-id <uuid>]

Interrupt a run, and optionally archive its session afterwards.

Flags:
  --run <id>                  the run to interrupt (required)
  --archive                   archive the session after the interrupt
  --session <id>              the session --archive archives (required with it)
  --retry-on-conflict         re-read the revision and retry once
  --request-id <uuid>         the idempotency key of the interrupt
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli stop --run <run-id>
  loom-cli stop --run <run-id> --session <session-id> --archive --json
"#,
    ),
    (
        "wait",
        r#"Usage: loom-cli wait --session <id> [--until blocked|terminal] [--timeout <seconds>]

Poll until the run blocks or reaches a terminal state; always time-bounded.

Flags:
  --session <id>              the session to poll (required)
  --until blocked|terminal    what to wait for (blocked by default)
  --timeout <seconds>         the poll deadline (60 by default)
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli wait --session <session-id> --until blocked --timeout 30
  loom-cli wait --session <session-id> --until terminal --timeout 600 --json
"#,
    ),
    (
        "status",
        r#"Usage: loom-cli status --session <id> [--format text|verb] [--tree]

Report the session and its latest run, and the tool call the run is executing
right now: its name, its id, how long it has been running, and its arguments
with credentials redacted and an over-long payload bounded.
A unique prefix of an id is enough, as in
'loom-cli status --session 08bb3935'.

Flags:
  --session <id>              the session to report (required)
  --format text|verb          one declaration line with verb
  --tree                      also print the project the session belongs to
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli status --session <session-id>
  loom-cli status --session 08bb3935
  loom-cli status --session <session-id> --tree
  loom-cli status --session <session-id> --format verb --json
"#,
    ),
    (
        "liveness",
        r#"Usage: loom-cli liveness --session <id>

Report alive, dead, gone, or unknown for one session, never guessing.

Flags:
  --session <id>              the session to classify (required)
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli liveness --session <session-id>
  loom-cli liveness --session <session-id> --json
"#,
    ),
    (
        "result",
        r#"Usage: loom-cli result --session <id> [--task <id>]

Report branch, head, diffstat, changed paths, and task evidence.

Flags:
  --session <id>              the session whose result to report (required)
  --task <id>                 also report that task's evidence links
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli result --session <session-id>
  loom-cli result --session <session-id> --task <task-id> --json
"#,
    ),
    (
        "retention",
        r#"Usage: loom-cli retention get|set

Report or change the worker-wide archive-retention policy.

Sub-verbs:
  get                         report the stored policy
  set                         merge fields into the stored policy

Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli retention get
  loom-cli retention set --window 14d --json
"#,
    ),
    (
        "retention get",
        r#"Usage: loom-cli retention get

Report the worker-wide archive-retention policy, with a disabled window as off.

Flags:
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli retention get
  loom-cli retention get --json
"#,
    ),
    (
        "retention set",
        r#"Usage: loom-cli retention set [--window <duration>] [--force-discard <bool>]
                              [--sub-agent <duration>]

Merge the given fields into the stored worker-wide archive-retention policy.
The next sweep applies it; the command never deletes anything itself.

Flags:
  --window <duration>         how long an archived session is kept
  --force-discard <bool>      discard dirty worktrees on the next sweep
  --sub-agent <duration>      the window of a delegated worktree
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli retention set --window 14d
  loom-cli retention set --window off --force-discard true --json
"#,
    ),
    (
        "providers",
        r#"Usage: loom-cli providers list|add|remove|discover|set-key|login|login-status

List the configured providers, register an OpenAI-compatible one, store an API
key, or sign in to GitHub Copilot through the worker's device flow.

Sub-verbs:
  list                        list the providers and their credentials
  add                         register an OpenAI-compatible provider
  remove                      remove an OpenAI-compatible provider and its key
  discover                    replace one provider's models with its /models
  set-key                     store a key read from a variable or a file
  login                       start the GitHub Copilot device-login flow
  login-status                poll one GitHub Copilot device login once

Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli providers list
  loom-cli providers add --id opencode-go --kind openai-compatible \
    --endpoint https://opencode.ai/inference/go/openai/v1/chat/completions \
    --model qwen3.8-flash
  loom-cli providers set-key --provider openai --from-env OPENAI_API_KEY
  loom-cli providers login --provider github-copilot
  loom-cli providers remove --id opencode-go
"#,
    ),
    (
        "providers list",
        r#"Usage: loom-cli providers list

List the configured providers and whether each has a credential. No secret,
credential reference, or key is ever printed.

Flags:
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli providers list
  loom-cli providers list --json
"#,
    ),
    (
        "providers set-key",
        r#"Usage: loom-cli providers set-key --provider <id>
                              (--from-env <NAME> | --key-file <path>)

Store an API key for openai, deepseek, or an openai-compatible provider. The
key is read from a variable or a file, never from the command line.

Flags:
  --provider <id>             the provider to configure (required)
  --from-env <NAME>           read the key from that variable
  --key-file <path>           read the key from a file
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli providers set-key --provider openai --from-env OPENAI_API_KEY
  loom-cli providers set-key --provider deepseek --key-file ~/.config/loom/deepseek.key --json
  loom-cli providers set-key --provider opencode-go --key-file ~/.config/loom/opencode.key
"#,
    ),
    (
        "providers add",
        r#"Usage: loom-cli providers add --id <id> --kind openai-compatible
                              --endpoint <url> [--model <id>]...
                              [--default-model <id>]

Register an OpenAI-compatible provider that the worker did not seed, then store
its key with 'providers set-key --provider <id>'.

Flags:
  --id <id>                   the provider id, such as opencode-go (required)
  --kind <kind>               openai-compatible (required)
  --endpoint <url>            the chat-completions URL (required)
  --model <id>                a model the endpoint serves; repeatable, and at
                              least one is required
  --default-model <id>        the model 'run' starts when it derives one; it
                              must be one of the --model ids and is stored
                              first
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

A provider without a stored key is not restored after a worker restart, so add
it and store its key in the same session.

Examples:
  loom-cli providers add --id opencode-go --kind openai-compatible \
    --endpoint https://opencode.ai/inference/go/openai/v1/chat/completions \
    --model qwen3.8-flash --model glm-5.3-flash --default-model qwen3.8-flash
  loom-cli providers set-key --provider opencode-go \
    --key-file ~/.config/loom/opencode.key
  loom-cli providers discover --provider opencode-go
"#,
    ),
    (
        "providers remove",
        r#"Usage: loom-cli providers remove --id <id>

Remove an OpenAI-compatible provider and the API key stored for it. A built-in
provider (openai, deepseek, ollama, github-copilot, deterministic) is refused.

Flags:
  --id <id>                   the provider to remove (required)
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli providers remove --id opencode-go
  loom-cli providers remove --id opencode-go --json
"#,
    ),
    (
        "providers discover",
        r#"Usage: loom-cli providers discover --provider <id>

Replace one provider's model catalog with the catalog its endpoint's /models
returns. The worker stores the answer, so a later restart serves it without
contacting the provider. Store the API key first when the endpoint requires
one.

Flags:
  --provider <id>             the provider to refresh (required)
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli providers discover --provider opencode-go
  loom-cli providers discover --provider opencode-go --json
"#,
    ),
    (
        "providers login",
        r#"Usage: loom-cli providers login --provider github-copilot [--no-wait]
                                [--timeout <seconds>]

Start the GitHub Copilot device-login flow on the worker, print only the public
verification URL and user code, and poll until the login is configured, fails,
or times out. The worker performs the OAuth exchange and stores the credential;
this client never handles a token.

Requires a secure worker connection (wss:// or loopback ws://);
--allow-insecure-remote does not override this check. Needs configure_providers.

Exit codes: 0 when configured (or after a successful start with --no-wait),
1 when the login fails, and 4 (deadline_exceeded) when polling times out.

Flags:
  --provider <id>             provider to sign in to: github-copilot (required)
  --no-wait                   print the public code and login_id without polling
  --timeout <seconds>         bound the poll (defaults to expires_in)
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli providers login --provider github-copilot
  loom-cli providers login --provider github-copilot --no-wait --json
  loom-cli providers login --provider github-copilot --timeout 120
"#,
    ),
    (
        "providers login-status",
        r#"Usage: loom-cli providers login-status --login-id <id>

Poll the status of an in-flight GitHub Copilot device login once. Text prints
only the status word (pending, configured, or failed); --json reports
{login_id, status, message?}. Never prints a token.

Requires a secure worker connection (wss:// or loopback ws://);
--allow-insecure-remote does not override this check. Needs configure_providers.

Exit codes: 0 for configured, 4 for pending, 1 for failed.

Flags:
  --login-id <id>             the login id returned by 'providers login' (required)
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli providers login-status --login-id <login-id>
  loom-cli providers login-status --login-id <login-id> --json
"#,
    ),
    (
        "models",
        r#"Usage: loom-cli models list [--provider <id>]

List the models of the configured providers.

Sub-verbs:
  list                        list the models and one default per provider

Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli models list
  loom-cli models list --provider deepseek --json
"#,
    ),
    (
        "models list",
        r#"Usage: loom-cli models list [--provider <id>]

List the models of the configured providers and mark one default per provider.
No secret is printed.

Flags:
  --provider <id>             keep only that exact provider
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli models list
  loom-cli models list --provider deepseek --json
"#,
    ),
    (
        "session",
        r#"Usage: loom-cli session archive|delete <session-id>

Archive or delete one session.

Sub-verbs:
  archive                     keep the transcript and every checkout
  delete                      delete an archived session for good

Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli session archive <session-id>
  loom-cli session delete <session-id> --yes --json
"#,
    ),
    (
        "session archive",
        r#"Usage: loom-cli session archive <session-id> [--yes] [--request-id <uuid>]

Archive one session, keeping its transcript, checkpoints, and every checkout.
--yes is required when the id is a project root whose archive also reaches its
descendants.

Flags:
  --yes                       acknowledge a project-root cascade
  --request-id <uuid>         the idempotency key of the archive
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli session archive <session-id>
  loom-cli session archive <project-root-id> --yes --json
"#,
    ),
    (
        "session delete",
        r#"Usage: loom-cli session delete <session-id> [--force] [--yes] [--request-id <uuid>]

Delete an archived session, or a project root with its descendants. --yes is
required for a cascade or with --force, and nothing restores a deleted session.

Flags:
  --force                     discard dirty or locked worktrees
  --yes                       acknowledge a cascade or a force discard
  --request-id <uuid>         the idempotency key of the deletion
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli session delete <session-id>
  loom-cli session delete <project-root-id> --yes --json
"#,
    ),
    (
        "delete",
        r#"Usage: loom-cli delete <session-id> [--force] [--yes] [--request-id <uuid>]

Delete an archived session, or a project root with its descendants; the same
operation as 'session delete', and irreversible.

Flags:
  --force                     discard dirty or locked worktrees
  --yes                       acknowledge a cascade or a force discard
  --request-id <uuid>         the idempotency key of the deletion
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli delete <session-id>
  loom-cli delete <project-root-id> --yes --json
"#,
    ),
    (
        "project",
        r#"Usage: loom-cli project <sub-verb> [flags]

Read a project's hierarchy, tasks, children, messages, worktrees, and child
model policy; direct or control one delegated child; archive or delete a
project.

Sub-verbs:
  get <session-id>            members and the project it was branched from
  tree <session-id>           the hierarchy as a tree
  tasks <session-id>          delegated tasks with status
  children <session-id>       direct child agents
  messages <session-id>       delegated-agent message history
  send <session-id>           direct a delegated child's active run
  child pause|resume|interrupt|cancel <task-id>
                              control one delegated child task
  archive <session-id>        archive a project root and its idle members
  delete <session-id>         delete a project root and its tree
  worktrees <session-id>      the checkouts the snapshot records
  worktree get|diff|integrate|cleanup <session-id> --task <task-id>
                              inspect or land one delegated checkout
  models get|set <session-id> the models delegated children run on

Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project get <session-id>
  loom-cli project children <session-id> --json
"#,
    ),
    (
        "project get",
        r#"Usage: loom-cli project get <session-id>

Report one project's members and the project it was branched from.

Flags:
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project get <session-id>
  loom-cli project get <session-id> --json
"#,
    ),
    (
        "project models",
        r#"Usage: loom-cli project models get|set <session-id>

Report or change the models the project's delegated children run on.

Sub-verbs:
  get                         the stored default and per-kind models
  set                         change only the entries a flag names

Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project models get <session-id>
  loom-cli project models set <project-root-id> --child-model deepseek-flash
"#,
    ),
    (
        "project models get",
        r#"Usage: loom-cli project models get <session-id>

Report the models the project's delegated children run on: the default child
model and one model per kind of work. The policy belongs to the project root,
so a member session is resolved to its root first; the printed project line
names that root. A child the agent delegates with a mapped `kind` runs on that
kind's model, any other child on the default, and without a default it reuses
its parent's model. A model the agent names explicitly overrides the project.

Flags:
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project models get <project-root-id>
  loom-cli project models get <session-id> --json
"#,
    ),
    (
        "project models set",
        r#"Usage: loom-cli project models set <project-root-id>
                      [--child-model <id> | --no-child-model]
                      [--child-model-for <kind>=<id>]... [--unset-kind <kind>]...
                      [--clear] [--request-id <uuid>]

Change the models the project's delegated children run on, and print the
stored result. Only the entries a flag names change; --clear starts from an
empty policy. A kind is 1 to 32 characters of a-z, 0-9, '_' or '-' such as
cheap, coding, review, or vision, and at most 16 kinds are stored. The worker
refuses a model it has not configured; 'loom-cli models list' shows them.

Flags:
  --child-model <id>          the default model of delegated children
  --no-child-model            remove the default; children reuse their parent's
  --child-model-for <k>=<id>  the model of children of kind k; repeatable
  --unset-kind <kind>         remove one kind's model; repeatable
  --clear                     drop every entry before applying the others
  --request-id <uuid>         the idempotency key of the change
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project models set <project-root-id> --child-model deepseek-flash
  loom-cli project models set <project-root-id> --child-model-for cheap=deepseek-flash \
    --child-model-for vision=<vision-model-id> --json
  loom-cli project models set <project-root-id> --clear
"#,
    ),
    (
        "project tree",
        r#"Usage: loom-cli project tree <session-id>

Print the project hierarchy as an indented tree, rooted at the project root.

Flags:
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project tree <session-id>
  loom-cli project tree <project-root-id> --json
"#,
    ),
    (
        "project tasks",
        r#"Usage: loom-cli project tasks <session-id>

List the project's delegated tasks with status, owner, target, and intent.

Flags:
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project tasks <session-id>
  loom-cli project tasks <session-id> --json
"#,
    ),
    (
        "project children",
        r#"Usage: loom-cli project children <session-id>

List the direct child agents with their task, run, and blocking state.

Flags:
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project children <session-id>
  loom-cli project children <session-id> --json
"#,
    ),
    (
        "project messages",
        r#"Usage: loom-cli project messages <session-id> [--after <seq>] [--limit <n>]

Print one page of the project's agent message history. --limit is 1..512 and
100 by default.

Flags:
  --after <seq>               resume after that project message sequence
  --limit <n>                 the page size (1 to 512, 100 by default)
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project messages <session-id>
  loom-cli project messages <session-id> --after 40 --limit 20 --json
"#,
    ),
    (
        "project send",
        r#"Usage: loom-cli project send <session-id> (--text <text> | --text-file <path>)
                              [--request-id <uuid>]

Direct the active run of a delegated child and print its state.

Flags:
  --text <text>               the direction to send
  --text-file <path>          read the direction from a file instead
  --request-id <uuid>         the idempotency key of the direction
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project send <child-session-id> --text 'prefer the smaller diff'
  loom-cli project send <child-session-id> --text-file direction.md --json
"#,
    ),
    (
        "project child",
        r#"Usage: loom-cli project child pause|resume|interrupt|cancel <task-id> --session <id>
                              [--request-id <uuid>]

Control one delegated child task. The manager session comes from the project
snapshot, never from a flag.

Flags:
  --session <id>              the project member session to read (required)
  --request-id <uuid>         the idempotency key of the control request
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project child pause <task-id> --session <session-id>
  loom-cli project child cancel <task-id> --session <session-id> --json
"#,
    ),
    (
        "project child pause",
        r#"Usage: loom-cli project child pause <task-id> --session <id> [--request-id <uuid>]

Pause one delegated child task; its run stops at the next safe point.

Flags:
  --session <id>              the project member session to read (required)
  --request-id <uuid>         the idempotency key of the control request
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project child pause <task-id> --session <session-id>
  loom-cli project child pause <task-id> --session <session-id> --json
"#,
    ),
    (
        "project child resume",
        r#"Usage: loom-cli project child resume <task-id> --session <id> [--request-id <uuid>]

Resume one paused delegated child task.

Flags:
  --session <id>              the project member session to read (required)
  --request-id <uuid>         the idempotency key of the control request
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project child resume <task-id> --session <session-id>
  loom-cli project child resume <task-id> --session <session-id> --json
"#,
    ),
    (
        "project child interrupt",
        r#"Usage: loom-cli project child interrupt <task-id> --session <id> [--request-id <uuid>]

Interrupt the run of one delegated child task, keeping the task and its
checkout.

Flags:
  --session <id>              the project member session to read (required)
  --request-id <uuid>         the idempotency key of the control request
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project child interrupt <task-id> --session <session-id>
  loom-cli project child interrupt <task-id> --session <session-id> --json
"#,
    ),
    (
        "project child cancel",
        r#"Usage: loom-cli project child cancel <task-id> --session <id> [--request-id <uuid>]

Cancel one delegated child task and its run.

Flags:
  --session <id>              the project member session to read (required)
  --request-id <uuid>         the idempotency key of the control request
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project child cancel <task-id> --session <session-id>
  loom-cli project child cancel <task-id> --session <session-id> --json
"#,
    ),
    (
        "project archive",
        r#"Usage: loom-cli project archive <session-id> [--request-id <uuid>]

Archive a project root with its idle members. The id must name such a root.

Flags:
  --request-id <uuid>         the idempotency key of the archive
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project archive <project-root-id>
  loom-cli project archive <project-root-id> --json
"#,
    ),
    (
        "project migrate",
        r#"Usage: loom-cli project migrate <session-id> --to <url> [flags]
       loom-cli project migrate <session-id> --dry-run

Move a project's history (sessions, runs, transcripts, checkpoints and tasks)
to another worker, then archive it here. Working files, Git checkouts, access
grants and credentials are not moved: the target lists the repositories and
folders to attach again. The move is refused while work is
running, and while a checkout holds uncommitted files or unpushed commits
unless --acknowledge-local-state is passed.

Flags:
  --to <url>                  WebSocket URL of the target worker
  --to-token-file <path>      target bearer token (default: <state dir>/
                              <host>_<port> of --to)
  --to-workspace <id>         target workspace (default: the most recently
                              updated one, or a new "Default")
  --dry-run                   only report what would be left behind
  --acknowledge-local-state   move although local work stays behind
  --keep-source               do not archive the project on this worker
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project migrate <project-root-id> --dry-run
  loom-cli project migrate <project-root-id> --to wss://other.example/ws
"#,
    ),
    (
        "project delete",
        r#"Usage: loom-cli project delete <session-id> [--force] [--yes] [--request-id <uuid>]

Delete a project root and its tree. The id must name such a root, and --yes is
required because deleting a project is irreversible.

Flags:
  --force                     discard dirty or locked worktrees
  --yes                       confirm the deletion
  --request-id <uuid>         the idempotency key of the deletion
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project delete <project-root-id> --yes
  loom-cli project delete <project-root-id> --force --yes --json
"#,
    ),
    (
        "project worktrees",
        r#"Usage: loom-cli project worktrees <session-id>

List the checkouts the project's snapshot records, in snapshot order.

Flags:
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project worktrees <project-root-id>
  loom-cli project worktrees <project-root-id> --json
"#,
    ),
    (
        "project worktree",
        r#"Usage: loom-cli project worktree get|diff|integrate|cleanup <session-id> --task <task-id>

Inspect, land, or clean up the checkout one delegated task records.

Sub-verbs:
  get                         the durable worktree record
  diff                        the worker's bounded review of the checkout
  integrate                   fast-forward the parent with the result revision
  cleanup                     keep, remove, or discard the checkout

Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project worktree diff <session-id> --task <task-id>
  loom-cli project worktree cleanup <session-id> --task <task-id> --keep
"#,
    ),
    (
        "project worktree get",
        r#"Usage: loom-cli project worktree get <session-id> --task <task-id>

Report one delegated task's durable worktree record without opening it.

Flags:
  --task <task-id>            the delegated task (required)
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project worktree get <project-root-id> --task <task-id>
  loom-cli project worktree get <project-root-id> --task <task-id> --json
"#,
    ),
    (
        "project worktree diff",
        r#"Usage: loom-cli project worktree diff <session-id> --task <task-id>

Report the worker's bounded review of one checkout. The client never runs Git
and never re-bounds a diff it did not compute.

Flags:
  --task <task-id>            the delegated task (required)
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project worktree diff <project-root-id> --task <task-id>
  loom-cli project worktree diff <project-root-id> --task <task-id> --json
"#,
    ),
    (
        "project worktree integrate",
        r#"Usage: loom-cli project worktree integrate <session-id> --task <task-id>
                                    [--expected-parent-revision <rev>]
                                    [--request-id <uuid>]

Fast-forward the parent with the task's result revision. A conflict is
reported, never retried.

Flags:
  --task <task-id>            the delegated task (required)
  --expected-parent-revision <rev>
                              the parent tip the integration expects
  --request-id <uuid>         the idempotency key of the integration
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project worktree integrate <project-root-id> --task <task-id>
  loom-cli project worktree integrate <project-root-id> --task <task-id> --json
"#,
    ),
    (
        "project worktree cleanup",
        r#"Usage: loom-cli project worktree cleanup <session-id> --task <task-id>
                                  (--keep | --remove | --discard) [--yes]
                                  [--request-id <uuid>]

Keep or remove the checkout recorded for one delegated task. --discard throws
away uncommitted changes and needs --yes.

Flags:
  --task <task-id>            the delegated task (required)
  --keep                      retain the checkout
  --remove                    remove it; refused while it holds changes
  --discard                   remove it with those changes (needs --yes)
  --yes                       confirm a discard
  --request-id <uuid>         the idempotency key of the cleanup
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli project worktree cleanup <project-root-id> --task <task-id> --keep
  loom-cli project worktree cleanup <project-root-id> --task <task-id> --discard --yes --json
"#,
    ),
    (
        "wire",
        r#"Usage: loom-cli wire dump <frame-file>

Render one captured binary WebSocket frame as JSON. Runs without a worker.

Flags:
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli wire dump frame.bin
  loom-cli wire dump frame.bin --json
"#,
    ),
    (
        "jev",
        r#"Usage: loom-cli jev status|ask|triage [flags]

Call the Jev decision model for a supervision judgement this client makes
itself: whether a Jev key is configured, one raw choice question, or a
suggested verdict for the approval a session waits on. No core crate is
involved and the worker is never asked about Jev.

Sub-verbs:
  status                      the key, endpoint, and model a call would use
  ask                         one choice question, with its probabilities
  triage --session <id>       a verdict for the pending approval of a session

Flags:
  --source <opencode|typesafe>  the endpoint and model, and the default key
  --key-file <path>             the key file (default ~/.config/loom/<source>.key)
  --endpoint <url>              override the endpoint
  --model <id>                  override the model
  --json                        print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli jev --help
  loom-cli jev status --json
"#,
    ),
    (
        "jev status",
        r#"Usage: loom-cli jev status [--source <opencode|typesafe>] [--key-file <path>]
                            [--endpoint <url>] [--model <id>] [--json]

Report whether a Jev key is configured, the path it is read from, and the
endpoint and model a call would use. The key itself is never printed, and this
verb needs neither a worker nor a token.

Flags:
  --source <opencode|typesafe>  the endpoint and model, and the default key
  --key-file <path>             the key file (default ~/.config/loom/<source>.key)
  --endpoint <url>              override the endpoint
  --model <id>                  override the model
  --json                        print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli jev status
  loom-cli jev status --source opencode --json
"#,
    ),
    (
        "jev ask",
        r#"Usage: loom-cli jev ask (--state <text> | --state-file <path>)
                 --question <text>
                 (--option <label>[=<when it applies>])...
                 [--source <opencode|typesafe>] [--key-file <path>]
                 [--endpoint <url>] [--model <id>] [--json]

Ask the decision model one choice question over a bounded state, and print the
chosen label, its confidence, and the full probability distribution. At least
two --option labels are required; the text after `=` says when that option
applies, which is how the service is asked to interpret each label.

Flags:
  --state <text>                the situation, as compactly as possible
  --state-file <path>           the same state, read from a file
  --question <text>             the instruction for the choice
  --option <label>[=<when>]     one label; repeat for each option
  --source <opencode|typesafe>  the endpoint and model, and the default key
  --key-file <path>             the key file (default ~/.config/loom/<source>.key)
  --endpoint <url>              override the endpoint
  --model <id>                  override the model
  --json                        print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli jev ask --state 'The build passes.' --question 'Is the change safe?' \
    --option approve='safe to merge' --option ask_user='a person must look'
  loom-cli jev ask --state-file /tmp/state.txt --question 'Which crate?' \
    --option cli --option server --json
"#,
    ),
    (
        "jev triage",
        r#"Usage: loom-cli jev triage --session <session-id> [--apply]
                           [--threshold <0..1>] [--request-id <uuid>]
                           [--source <opencode|typesafe>] [--key-file <path>]
                           [--endpoint <url>] [--model <id>] [--json]

Read the approval a session waits on, ask the decision model for a verdict, and
print it with its confidence. It never approves anything by itself: --apply
approves the pending call only when the verdict is approve, its confidence is
at or above --threshold (0.9 by default), the call is a read tool, and every
path argument resolves inside the session root.

Flags:
  --session <session-id>        the session whose approval is triaged
  --apply                       approve the call when every guard passes
  --threshold <0..1>            the confidence --apply requires (default 0.9)
  --request-id <uuid>           the idempotency key of the approval
  --source <opencode|typesafe>  the endpoint and model, and the default key
  --key-file <path>             the key file (default ~/.config/loom/<source>.key)
  --endpoint <url>              override the endpoint
  --model <id>                  override the model
  --json                        print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli jev triage --session <session-id>
  loom-cli jev triage --session <session-id> --apply --threshold 0.95 --json
"#,
    ),
    (
        "cache",
        r#"Usage: loom-cli cache prune [--yes] [--cache-root <path>]

List the per-session build caches of the connected worker's instance, or remove
the ones no session can use again.

Sub-verbs:
  prune                       list the caches, or remove the reclaimable ones

Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli cache prune
  loom-cli cache prune --yes
"#,
    ),
    (
        "cache prune",
        r#"Usage: loom-cli cache prune [--yes] [--cache-root <path>]

List every per-session build cache of the connected worker's instance with its
size and the state of the session that owns it. The command is a dry run unless
--yes is given, and even then it only removes a cache whose session is archived
or no longer exists: a cache of a session that still exists is always kept, an
entry named by something that is not a session id is never removed, and an
entry whose session the worker refuses to report is kept because its state is
unknown.

Archiving a session and deleting one already reclaim its cache, and a worker
sweeps the caches of vanished sessions when it starts, so this is the repair
tool for what a failed removal or an interrupted process left behind. The
worker reports each session's state and is asked about it by id, so the verb
needs a reachable worker.

Flags:
  --yes                       remove the reclaimable caches instead of only
                              listing them
  --cache-root <path>         the build-cache directory to inspect; by default
                              <state dir>/<host>_<port>/state.build-cache is
                              derived from the connected URL, which only names
                              a directory on this machine, so a non-loopback
                              worker needs this flag
  --json                      print one JSON envelope instead of text
Global flags are accepted anywhere; see 'loom-cli --help'.

Examples:
  loom-cli cache prune
  loom-cli cache prune --cache-root ~/.local/state/loom/worker/state.build-cache
  loom-cli cache prune --yes --json
"#,
    ),
];

/// The help text a command line asking for help prints: the named verb's page
/// when the table knows it, the global manual otherwise.
pub(crate) fn help_text(arguments: &[String]) -> &'static str {
    let words = verb_words(arguments);
    for length in (1..=words.len()).rev() {
        let key = words[..length].join(" ");
        if let Some((_, text)) = VERB_HELP.iter().find(|(name, _)| *name == key) {
            return text;
        }
    }
    HELP
}

/// The first three positional words of a command line, so help can name the verb
/// (`project worktree integrate`) even when the rest of the line would be
/// rejected. A flag's value is skipped for the flags whose arity says it takes
/// one, so `--session <id>` never becomes a verb word.
fn verb_words(arguments: &[String]) -> Vec<&str> {
    let mut words = Vec::new();
    let mut skip_value = false;
    for argument in arguments {
        if skip_value {
            skip_value = false;
            continue;
        }
        if argument.starts_with('-') {
            // `--flag=value` already carries its value.
            skip_value = !argument.contains('=') && arity(argument).unwrap_or(false);
            continue;
        }
        words.push(argument.as_str());
        if words.len() == 3 {
            break;
        }
    }
    words
}

/// Every flag the parser knows, with whether it takes a value.
pub(super) fn arity(name: &str) -> Option<bool> {
    Some(match name {
        "--connect" | "--token-file" | "--token" | "--ca-file" | "--max-frame-bytes" => true,
        "--allow-insecure-remote" | "--json" | "--help" | "-h" => false,
        "--workspace" | "--session" | "--after" | "--cursor-file" | "--format" | "--max-bytes"
        | "--lines" | "--limit" => true,
        "--archived" | "--metadata" | "--follow" => false,
        "--task" | "--task-file" | "--name" | "--model" | "--repo" | "--revision" | "--path"
        | "--as-directory" | "--approval-policy" | "--request-id" | "--text-file" => true,
        "--run" | "--text" | "--tool-call" | "--reason" | "--until" | "--timeout" => true,
        "--window" | "--force-discard" | "--sub-agent" => true,
        "--cache-root" => true,
        "--provider" | "--from-env" | "--key-file" | "--key" | "--api-key" | "--login-id" => true,
        "--no-wait" => false,
        "--id" | "--kind" | "--endpoint" | "--default-model" => true,
        "--expected-parent-revision" | "--project" => true,
        "--new" | "--archive" | "--retry-on-conflict" | "--force" | "--yes" | "--tree" => false,
        "--keep" | "--remove" | "--discard" => false,
        "--to" | "--to-token-file" | "--to-workspace" => true,
        "--dry-run" | "--acknowledge-local-state" | "--keep-source" => false,
        "--child-model" | "--child-model-for" | "--unset-kind" => true,
        "--no-child-model" | "--clear" => false,
        "--source" | "--state" | "--state-file" | "--question" | "--option" | "--threshold" => true,
        "--apply" => false,
        _ => return None,
    })
}

/// Whether any token before `--` is a help flag, not the value of another
/// flag. This keeps `run --task -h` from printing help instead of running.
pub(super) fn has_help_flag(arguments: &[String]) -> bool {
    let mut index = 0;
    while index < arguments.len() {
        let argument = &arguments[index];
        if argument == "--" {
            break;
        }
        if argument == "--help" || argument == "-h" {
            return true;
        }
        if argument.starts_with('-') {
            let (name, inline) = match argument.split_once('=') {
                Some((name, _)) => (name, true),
                None => (argument.as_str(), false),
            };
            if arity(name) == Some(true) && !inline {
                index += 1;
            }
        }
        index += 1;
    }
    false
}
