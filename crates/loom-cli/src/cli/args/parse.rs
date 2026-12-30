use super::help::{arity, has_help_flag};
use super::*;

struct Flag {
    name: String,
    value: Option<String>,
}

/// Collects the flags of one verb and reports any the verb does not use.
struct FlagSet {
    verb: String,
    flags: Vec<Flag>,
}

impl FlagSet {
    fn value(&mut self, name: &str) -> Option<String> {
        let index = self.flags.iter().position(|flag| flag.name == name)?;
        self.flags.remove(index).value
    }

    /// Every value of a repeatable flag, in command-line order.
    fn values(&mut self, name: &str) -> Vec<String> {
        let mut values = Vec::new();
        while let Some(index) = self.flags.iter().position(|flag| flag.name == name) {
            values.extend(self.flags.remove(index).value);
        }
        values
    }

    fn required(&mut self, name: &str) -> Result<String, String> {
        self.value(name)
            .ok_or_else(|| format!("{} requires {name} <value>", self.verb))
    }

    fn flag(&mut self, name: &str) -> bool {
        let Some(index) = self.flags.iter().position(|flag| flag.name == name) else {
            return false;
        };
        self.flags.remove(index);
        true
    }

    fn finish(self) -> Result<(), String> {
        match self.flags.first() {
            Some(flag) => Err(format!(
                "flag '{}' does not apply to '{}'",
                flag.name, self.verb
            )),
            None => Ok(()),
        }
    }
}

pub(crate) fn parse(arguments: &[String]) -> Result<Parsed, String> {
    // Help wins over everything else on the line, including an argument that
    // would otherwise be rejected, so asking for help always explains the
    // surface instead of failing on one token. A line that names a verb gets
    // that verb's own page; one that names none, or names an unknown verb,
    // gets the global manual. Only a help flag, never a help-shaped value of
    // another flag, wins.
    if has_help_flag(arguments) {
        return Ok(Parsed::Help(help_text(arguments)));
    }
    let (flags, positionals) = split(arguments)?;
    let mut globals = Globals::default();
    let mut verb_flags = Vec::new();
    for flag in flags {
        match flag.name.as_str() {
            "--connect" => globals.connect = Some(flag.value.unwrap_or_default()),
            "--token-file" => {
                globals.token_file = Some(PathBuf::from(flag.value.unwrap_or_default()));
            }
            "--ca-file" => globals.ca_file = Some(PathBuf::from(flag.value.unwrap_or_default())),
            "--allow-insecure-remote" => globals.allow_insecure_remote = true,
            "--json" => globals.json = true,
            "--max-frame-bytes" => {
                let value = flag.value.unwrap_or_default();
                let bytes = value.parse::<usize>().map_err(|_| {
                    format!("--max-frame-bytes must be a positive byte count, got '{value}'")
                })?;
                if bytes == 0 {
                    return Err("--max-frame-bytes must be greater than zero".to_owned());
                }
                globals.max_frame_bytes = Some(bytes);
            }
            _ => verb_flags.push(flag),
        }
    }

    let Some(name) = positionals.first() else {
        return Err("missing verb; try --help".to_owned());
    };
    let rest = &positionals[1..];
    let mut flags = FlagSet {
        verb: name.clone(),
        flags: verb_flags,
    };
    let verb = match name.as_str() {
        "doctor" => {
            no_positionals(&flags.verb, rest)?;
            Verb::Doctor
        }
        "node" => {
            no_positionals(&flags.verb, rest)?;
            Verb::Node
        }
        "whoami" => {
            no_positionals(&flags.verb, rest)?;
            Verb::WhoAmI
        }
        "ls" => {
            no_positionals(&flags.verb, rest)?;
            Verb::Ls {
                workspace: optional_id(flags.value("--workspace"))?,
                archived: flags.flag("--archived"),
            }
        }
        "get" => {
            let Some(session) = rest.first() else {
                return Err("get requires a <session-id>".to_owned());
            };
            if rest.len() > 1 {
                return Err(format!("get takes one session id, got '{}'", rest[1]));
            }
            Verb::Get {
                session: parse_session_ref("session id", session)?,
                metadata: flags.flag("--metadata"),
            }
        }
        "events" => {
            no_positionals(&flags.verb, rest)?;
            let session = flags.required("--session")?;
            let after =
                match flags.value("--after") {
                    Some(value) => Some(value.parse::<u64>().map_err(|_| {
                        format!("--after must be an event sequence, got '{value}'")
                    })?),
                    None => None,
                };
            // `--timeout` bounds a follow only. A plain read already ends at the
            // journal head, so the flag there would promise a bound it does not
            // need and is refused instead of ignored.
            let follow = flags.flag("--follow");
            let timeout_secs = match flags.value("--timeout") {
                None => None,
                Some(value) => {
                    let seconds = value
                        .parse::<u64>()
                        .map_err(|_| format!("--timeout must be a second count, got '{value}'"))?;
                    if seconds == 0 {
                        return Err("--timeout must be greater than zero".to_owned());
                    }
                    if !follow {
                        return Err(
                            "--timeout bounds events --follow; a plain read already ends at the \
                             journal head"
                                .to_owned(),
                        );
                    }
                    Some(seconds)
                }
            };
            Verb::Events(EventsArgs {
                session: parse_session_ref("session id", &session)?,
                after,
                cursor_file: flags.value("--cursor-file").map(PathBuf::from),
                follow,
                timeout_secs,
                format: parse_format(flags.value("--format"))?,
                max_bytes: parse_max_bytes(flags.value("--max-bytes"))?,
            })
        }
        "peek" => {
            no_positionals(&flags.verb, rest)?;
            let session = flags.required("--session")?;
            let lines = match flags.value("--lines") {
                Some(value) => {
                    let lines = value
                        .parse::<u32>()
                        .map_err(|_| format!("--lines must be a count, got '{value}'"))?;
                    if lines == 0 {
                        return Err("--lines must be greater than zero".to_owned());
                    }
                    lines
                }
                None => DEFAULT_LINES,
            };
            Verb::Peek(PeekArgs {
                session: parse_session_ref("session id", &session)?,
                lines,
                format: parse_format(flags.value("--format"))?,
                max_bytes: parse_max_bytes(flags.value("--max-bytes"))?,
            })
        }
        "run" => {
            no_positionals(&flags.verb, rest)?;
            Verb::Run(Box::new(parse_run(&mut flags)?))
        }
        "send" => {
            no_positionals(&flags.verb, rest)?;
            let request_id = parse_request_id(&mut flags)?;
            Verb::Send {
                run: parse_id("run id", &flags.required("--run")?)?,
                text: flags.required("--text")?,
                request_id,
            }
        }
        "answer" => {
            no_positionals(&flags.verb, rest)?;
            let request_id = parse_request_id(&mut flags)?;
            Verb::Answer {
                run: parse_id("run id", &flags.required("--run")?)?,
                text: flags.required("--text")?,
                request_id,
            }
        }
        "approve" => {
            no_positionals(&flags.verb, rest)?;
            let request_id = parse_request_id(&mut flags)?;
            Verb::Approve {
                run: parse_id("run id", &flags.required("--run")?)?,
                tool_call: parse_id("tool call id", &flags.required("--tool-call")?)?,
                request_id,
            }
        }
        "deny" => {
            no_positionals(&flags.verb, rest)?;
            let request_id = parse_request_id(&mut flags)?;
            Verb::Deny {
                run: parse_id("run id", &flags.required("--run")?)?,
                tool_call: parse_id("tool call id", &flags.required("--tool-call")?)?,
                reason: flags.value("--reason"),
                request_id,
            }
        }
        "stop" => {
            no_positionals(&flags.verb, rest)?;
            let request_id = parse_request_id(&mut flags)?;
            let archive = flags.value("--session");
            let archive = match (flags.flag("--archive"), archive) {
                (true, Some(session)) => Some(parse_session_ref("session id", &session)?),
                (true, None) => {
                    return Err("stop --archive requires --session <session-id>".to_owned());
                }
                (false, Some(_)) => {
                    return Err("--session only applies to stop with --archive".to_owned());
                }
                (false, None) => None,
            };
            Verb::Stop {
                run: parse_id("run id", &flags.required("--run")?)?,
                archive,
                retry_on_conflict: flags.flag("--retry-on-conflict"),
                request_id,
            }
        }
        "wait" => {
            no_positionals(&flags.verb, rest)?;
            let session = flags.required("--session")?;
            let until = match flags.value("--until").as_deref() {
                None | Some("blocked") => WaitUntil::Blocked,
                Some("terminal") => WaitUntil::Terminal,
                Some(other) => {
                    return Err(format!(
                        "--until must be blocked or terminal, got '{other}'"
                    ));
                }
            };
            let timeout_secs = match flags.value("--timeout") {
                None => DEFAULT_WAIT_TIMEOUT_SECS,
                Some(value) => {
                    let seconds = value
                        .parse::<u64>()
                        .map_err(|_| format!("--timeout must be a second count, got '{value}'"))?;
                    if seconds == 0 {
                        return Err("--timeout must be greater than zero".to_owned());
                    }
                    seconds
                }
            };
            Verb::Wait {
                session: parse_session_ref("session id", &session)?,
                until,
                timeout_secs,
            }
        }
        "status" => {
            no_positionals(&flags.verb, rest)?;
            let session = flags.required("--session")?;
            let format = match flags.value("--format").as_deref() {
                None | Some("text") => StatusFormat::Text,
                Some("verb") => StatusFormat::Verb,
                Some(other) => {
                    return Err(format!("--format must be text or verb, got '{other}'"));
                }
            };
            let tree = flags.flag("--tree");
            if tree && format == StatusFormat::Verb {
                return Err(
                    "--tree reports a project, so use --format text to print its lines".to_owned(),
                );
            }
            Verb::Status {
                session: parse_session_ref("session id", &session)?,
                format,
                tree,
            }
        }
        "liveness" => {
            no_positionals(&flags.verb, rest)?;
            Verb::Liveness {
                session: parse_session_ref("session id", &flags.required("--session")?)?,
            }
        }
        "result" => {
            no_positionals(&flags.verb, rest)?;
            let session = flags.required("--session")?;
            let task = match flags.value("--task") {
                Some(value) => Some(parse_id("task id", &value)?),
                None => None,
            };
            Verb::Result {
                session: parse_session_ref("session id", &session)?,
                task,
            }
        }
        "retention" => parse_retention(&mut flags, rest)?,
        "cache" => parse_cache(&mut flags, rest)?,
        "providers" => parse_providers(&mut flags, rest)?,
        "models" => parse_models(&mut flags, rest)?,
        "jev" => parse_jev(&mut flags, rest)?,
        "wire" => parse_wire(&mut flags, rest)?,
        "session" => parse_session(&mut flags, rest)?,
        "project" => parse_project(&mut flags, rest)?,
        "fleet" => parse_fleet(&mut flags, rest)?,
        "pair" => parse_pair(&mut flags, rest)?,
        "delete" => {
            let Some(session) = rest.first() else {
                return Err("delete requires a <session-id>".to_owned());
            };
            if rest.len() > 1 {
                return Err(format!("delete takes one session id, got '{}'", rest[1]));
            }
            let force = flags.flag("--force");
            let yes = flags.flag("--yes");
            if force && !yes {
                return Err(
                    "delete --force discards dirty or locked worktrees; pass --yes to confirm"
                        .to_owned(),
                );
            }
            Verb::Delete {
                session: parse_session_ref("session id", session)?,
                force,
                yes,
                request_id: parse_request_id(&mut flags)?,
            }
        }
        other => return Err(format!("unknown verb '{other}'; try --help")),
    };
    flags.finish()?;
    Ok(Parsed::Run(Box::new(Invocation { globals, verb })))
}

/// Splits the arguments into flags and positional words, rejecting an unknown
/// flag, a missing value, and the command-line token.
fn split(arguments: &[String]) -> Result<(Vec<Flag>, Vec<String>), String> {
    let mut flags = Vec::new();
    let mut positionals = Vec::new();
    let mut index = 0;
    let mut options_ended = false;
    while index < arguments.len() {
        let argument = &arguments[index];
        if options_ended {
            positionals.push(argument.clone());
            index += 1;
            continue;
        }
        if argument == "--" {
            options_ended = true;
            index += 1;
            continue;
        }
        index += 1;
        if !argument.starts_with('-') {
            positionals.push(argument.clone());
            continue;
        }
        let (name, inline) = match argument.split_once('=') {
            Some((name, value)) if name.starts_with('-') => {
                (name.to_owned(), Some(value.to_owned()))
            }
            _ => (argument.clone(), None),
        };
        let Some(takes_value) = arity(&name) else {
            return Err(format!("unknown flag '{name}'"));
        };
        if name == "--token" {
            return Err(
                "the token must come from a file: --token is not accepted, use \
                 --token-file <path> or LOOM_TOKEN_FILE"
                    .to_owned(),
            );
        }
        if name == "--key" || name == "--api-key" {
            return Err(
                "a provider API key must not be passed on the command line; use \
                 --from-env <NAME> or --key-file <path>"
                    .to_owned(),
            );
        }
        if takes_value {
            let value = match inline {
                Some(value) if !value.is_empty() => value,
                Some(_) => return Err(format!("{name} requires a value")),
                None => {
                    let Some(value) = arguments.get(index) else {
                        return Err(format!("{name} requires a value"));
                    };
                    index += 1;
                    value.clone()
                }
            };
            flags.push(Flag {
                name,
                value: Some(value),
            });
        } else {
            if inline.is_some() {
                return Err(format!("{name} does not take a value"));
            }
            flags.push(Flag { name, value: None });
        }
    }
    Ok((flags, positionals))
}

fn parse_id<T: FromStr>(what: &str, value: &str) -> Result<T, String> {
    value
        .parse::<T>()
        .map_err(|_| format!("'{value}' is not a valid {what}"))
}

/// A session id argument: a full id, or a short prefix of one, which the verb
/// resolves against the worker's sessions before it runs.
fn parse_session_ref(what: &str, value: &str) -> Result<SessionRef, String> {
    SessionRef::parse(what, value)
}

/// The idempotency key `--request-id` names, or `None` when the flag was
/// absent, in which case the mutation uses a fresh id and is a new operation.
fn parse_request_id(flags: &mut FlagSet) -> Result<Option<RequestId>, String> {
    match flags.value("--request-id") {
        Some(value) => Ok(Some(value.parse::<RequestId>().map_err(|_| {
            format!("'{value}' is not a valid request id; --request-id takes a UUID")
        })?)),
        None => Ok(None),
    }
}

/// The `retention` sub-verbs: `get` reads the policy, `set` merges the given
/// fields into it. No flag on `set` means there is nothing to store.
fn parse_retention(flags: &mut FlagSet, rest: &[String]) -> Result<Verb, String> {
    let Some(sub_verb) = rest.first() else {
        return Err("retention requires 'get' or 'set'".to_owned());
    };
    if rest.len() > 1 {
        return Err(format!("retention takes one sub-verb, got '{}'", rest[1]));
    }
    flags.verb = format!("retention {sub_verb}");
    match sub_verb.as_str() {
        "get" => Ok(Verb::RetentionGet),
        "set" => {
            let window_ms = match flags.value("--window") {
                Some(value) => Some(
                    loom_core::parse_retention_window(&value, "--window")
                        .map_err(|error| error.message)?,
                ),
                None => None,
            };
            let force_discard_worktrees = match flags.value("--force-discard") {
                Some(value) => Some(
                    loom_core::parse_force_discard(&value, "--force-discard")
                        .map_err(|error| error.message)?,
                ),
                None => None,
            };
            let sub_agent_ms = match flags.value("--sub-agent") {
                Some(value) => Some(
                    loom_core::parse_retention_window(&value, "--sub-agent")
                        .map_err(|error| error.message)?,
                ),
                None => None,
            };
            if window_ms.is_none() && force_discard_worktrees.is_none() && sub_agent_ms.is_none() {
                return Err(
                    "retention set requires --window, --force-discard, or --sub-agent".to_owned(),
                );
            }
            Ok(Verb::RetentionSet(RetentionSetArgs {
                window_ms,
                force_discard_worktrees,
                sub_agent_ms,
            }))
        }
        other => Err(format!(
            "unknown retention sub-verb '{other}'; use get or set"
        )),
    }
}

/// The `cache` sub-verbs. `prune` is the one: it lists the per-session build
/// caches and, with `--yes`, removes the caches no session can use again.
fn parse_cache(flags: &mut FlagSet, rest: &[String]) -> Result<Verb, String> {
    let Some(sub_verb) = rest.first() else {
        return Err("cache requires 'prune'".to_owned());
    };
    if rest.len() > 1 {
        return Err(format!("cache takes one sub-verb, got '{}'", rest[1]));
    }
    flags.verb = format!("cache {sub_verb}");
    match sub_verb.as_str() {
        "prune" => {
            let root = match flags.value("--cache-root") {
                Some(value) if !value.trim().is_empty() => Some(PathBuf::from(value)),
                Some(_) => return Err("--cache-root requires a path".to_owned()),
                None => None,
            };
            Ok(Verb::CachePrune(CachePruneArgs {
                yes: flags.flag("--yes"),
                root,
            }))
        }
        other => Err(format!("unknown cache sub-verb '{other}'; use prune")),
    }
}

fn parse_wire(flags: &mut FlagSet, rest: &[String]) -> Result<Verb, String> {
    match rest {
        [sub_verb, path] if sub_verb == "dump" => {
            flags.verb = "wire dump".to_owned();
            Ok(Verb::WireDump {
                path: PathBuf::from(path),
            })
        }
        _ => Err("wire requires 'dump <frame-file>'".to_owned()),
    }
}

/// The `providers` sub-verbs. `list` takes no flags. `set-key` takes the
/// provider id and exactly one of `--from-env` or `--key-file`. `add`,
/// `remove`, and `discover` manage an operator-supplied OpenAI-compatible
/// provider and its model catalog. `login` and `login-status` drive the
/// worker-side GitHub Copilot device flow.
fn parse_providers(flags: &mut FlagSet, rest: &[String]) -> Result<Verb, String> {
    let Some(sub_verb) = rest.first() else {
        return Err(
            "providers requires 'list', 'add', 'remove', 'discover', 'set-key', 'login', or \
             'login-status'"
                .to_owned(),
        );
    };
    if rest.len() > 1 {
        return Err(format!("providers takes one sub-verb, got '{}'", rest[1]));
    }
    flags.verb = format!("providers {sub_verb}");
    match sub_verb.as_str() {
        "list" => Ok(Verb::ProvidersList),
        "set-key" => {
            let provider = provider_id(&flags.required("--provider")?)?;
            let from_env = flags.value("--from-env");
            let key_file = flags.value("--key-file");
            let source = match (from_env, key_file) {
                (Some(name), None) => ProviderKeySource::Env(env_var_name(&name)?),
                (None, Some(path)) => {
                    if path.trim().is_empty() {
                        return Err("--key-file requires a path".to_owned());
                    }
                    ProviderKeySource::File(PathBuf::from(path))
                }
                (Some(_), Some(_)) => {
                    return Err(
                        "providers set-key accepts --from-env or --key-file, not both".to_owned(),
                    );
                }
                (None, None) => {
                    return Err(
                        "providers set-key requires --from-env <NAME> or --key-file <path>"
                            .to_owned(),
                    );
                }
            };
            Ok(Verb::ProvidersSetKey(ProviderSetKeyArgs {
                provider,
                source,
            }))
        }
        "add" => parse_providers_add(flags),
        "remove" => {
            let provider = provider_id(&flags.required("--id")?)?;
            Ok(Verb::ProvidersRemove { provider })
        }
        "discover" => {
            let provider = provider_id(&flags.required("--provider")?)?;
            Ok(Verb::ProvidersDiscover { provider })
        }
        "login" => parse_providers_login(flags),
        "login-status" => {
            let raw = flags.required("--login-id")?;
            let login_id = raw.trim();
            if login_id.is_empty() {
                return Err("--login-id must not be empty".to_owned());
            }
            Ok(Verb::ProvidersLoginStatus {
                login_id: login_id.to_owned(),
            })
        }
        other => Err(format!(
            "unknown providers sub-verb '{other}'; use list, add, remove, discover, set-key, \
             login, or login-status"
        )),
    }
}

/// `providers login`: start the worker's GitHub Copilot device-login flow.
fn parse_providers_login(flags: &mut FlagSet) -> Result<Verb, String> {
    let provider = provider_id(&flags.required("--provider")?)?;
    if provider != "github-copilot" {
        return Err(format!(
            "providers login supports --provider github-copilot, got '{provider}'"
        ));
    }
    let no_wait = flags.flag("--no-wait");
    let timeout_secs = match flags.value("--timeout") {
        None => None,
        Some(value) => {
            let seconds = value
                .parse::<u64>()
                .map_err(|_| format!("--timeout must be a second count, got '{value}'"))?;
            if seconds == 0 {
                return Err("--timeout must be greater than zero".to_owned());
            }
            if no_wait {
                return Err("--timeout does not apply with --no-wait".to_owned());
            }
            Some(seconds)
        }
    };
    Ok(Verb::ProvidersLogin(ProviderLoginArgs {
        provider,
        no_wait,
        timeout_secs,
    }))
}

/// `providers add`: an OpenAI-compatible provider the operator supplies.
///
/// Only `--kind openai-compatible` is accepted, because every other provider
/// kind is seeded by the worker. At least one `--model` is required, and
/// `--default-model` must name one of them, so a provider never registers with
/// a model `run` cannot start.
fn parse_providers_add(flags: &mut FlagSet) -> Result<Verb, String> {
    let kind = flags.required("--kind")?;
    if !kind
        .trim()
        .replace('_', "-")
        .eq_ignore_ascii_case("openai-compatible")
    {
        return Err(format!(
            "providers add supports --kind openai-compatible, got '{}'",
            kind.trim()
        ));
    }
    let provider = provider_id(&flags.required("--id")?)?;
    let endpoint = flags.required("--endpoint")?;
    let endpoint = endpoint.trim().to_owned();
    if !(endpoint.starts_with("http://") || endpoint.starts_with("https://"))
        || endpoint
            .split_once("://")
            .is_none_or(|(_, rest)| rest.trim().is_empty())
    {
        return Err(format!(
            "--endpoint must be an http:// or https:// URL, got '{endpoint}'"
        ));
    }
    let mut models: Vec<String> = Vec::new();
    for model in flags.values("--model") {
        let model = model.trim().to_owned();
        if model.is_empty() || models.contains(&model) {
            continue;
        }
        models.push(model);
    }
    if models.is_empty() {
        return Err(
            "providers add requires at least one --model <id>; an OpenAI-compatible provider \
             needs the models it serves"
                .to_owned(),
        );
    }
    let default_model = flags
        .value("--default-model")
        .map(|model| model.trim().to_owned());
    if let Some(default) = &default_model
        && !models.contains(default)
    {
        return Err(format!(
            "--default-model '{default}' is not one of the --model ids; the default is stored \
             first, so it must be one of them"
        ));
    }
    Ok(Verb::ProvidersAdd(ProviderAddArgs {
        provider,
        endpoint,
        models,
        default_model,
    }))
}

/// The `models` sub-verbs. `list` takes the optional exact provider id.
fn parse_models(flags: &mut FlagSet, rest: &[String]) -> Result<Verb, String> {
    let Some(sub_verb) = rest.first() else {
        return Err("models requires 'list'".to_owned());
    };
    if rest.len() > 1 {
        return Err(format!("models takes one sub-verb, got '{}'", rest[1]));
    }
    flags.verb = format!("models {sub_verb}");
    match sub_verb.as_str() {
        "list" => {
            let provider = flags
                .value("--provider")
                .map(|value| provider_id(&value))
                .transpose()?;
            Ok(Verb::ModelsList { provider })
        }
        other => Err(format!("unknown models sub-verb '{other}'; use list")),
    }
}

/// The `jev` sub-verbs: the supervision helper that calls the decision model
/// directly instead of through the worker.
///
/// `status` and `ask` are local, so they never name a session and never need a
/// token; `triage` reads one session's approval from the worker and is the only
/// sub-verb that negotiates a capability.
fn parse_jev(flags: &mut FlagSet, rest: &[String]) -> Result<Verb, String> {
    let Some(sub_verb) = rest.first() else {
        return Err("jev requires 'status', 'ask', or 'triage'".to_owned());
    };
    if rest.len() > 1 {
        return Err(format!("jev takes one sub-verb, got '{}'", rest[1]));
    }
    flags.verb = format!("jev {sub_verb}");
    match sub_verb.as_str() {
        "status" => Ok(Verb::JevStatus(jev_flags(flags)?)),
        "ask" => {
            let state = match (flags.value("--state"), flags.value("--state-file")) {
                (Some(text), None) => text,
                (None, Some(path)) => std::fs::read_to_string(&path)
                    .map_err(|error| format!("could not read the state file '{path}': {error}"))?,
                (Some(_), Some(_)) => {
                    return Err("jev ask accepts --state or --state-file, not both".to_owned());
                }
                (None, None) => {
                    return Err("jev ask requires --state <text> or --state-file <path>".to_owned());
                }
            };
            if state.trim().is_empty() {
                return Err("the state to ask about must not be empty".to_owned());
            }
            if state.len() > MAX_JEV_STATE_BYTES {
                return Err(format!(
                    "the state is {} bytes, over the {MAX_JEV_STATE_BYTES} the endpoint accepts",
                    state.len()
                ));
            }
            let question = flags.required("--question")?;
            if question.trim().is_empty() {
                return Err("--question must not be empty".to_owned());
            }
            let options = parse_jev_options(flags.values("--option"))?;
            Ok(Verb::JevAsk(Box::new(JevAskArgs {
                state,
                question,
                options,
                flags: jev_flags(flags)?,
            })))
        }
        "triage" => {
            let session = parse_id("session id", &flags.required("--session")?)?;
            let threshold = match flags.value("--threshold") {
                None => DEFAULT_JEV_THRESHOLD,
                Some(value) => {
                    let threshold = value.parse::<f64>().map_err(|_| {
                        format!("--threshold must be a number between 0 and 1, got '{value}'")
                    })?;
                    // A NaN fails the range test, so it is refused as well.
                    if !(0.0..=1.0).contains(&threshold) {
                        return Err(format!(
                            "--threshold must be between 0 and 1, got '{value}'"
                        ));
                    }
                    threshold
                }
            };
            Ok(Verb::JevTriage(Box::new(JevTriageArgs {
                session,
                flags: jev_flags(flags)?,
                apply: flags.flag("--apply"),
                threshold,
                request_id: parse_request_id(flags)?,
            })))
        }
        other => Err(format!(
            "unknown jev sub-verb '{other}'; use status, ask, or triage"
        )),
    }
}

/// The flags every `jev` sub-verb shares. The key is not read here: the path is,
/// so a parsed command never carries a secret.
fn jev_flags(flags: &mut FlagSet) -> Result<JevFlags, String> {
    let source = flags.value("--source");
    if let Some(source) = &source
        && !matches!(source.as_str(), "typesafe" | "opencode")
    {
        return Err(format!(
            "--source must be typesafe or opencode, got '{source}'"
        ));
    }
    let key_file = flags.value("--key-file").map(PathBuf::from);
    if let Some(path) = &key_file
        && path.as_os_str().is_empty()
    {
        return Err("--key-file requires a path".to_owned());
    }
    let endpoint = flags.value("--endpoint");
    if let Some(endpoint) = &endpoint
        && !(endpoint.starts_with("http://") || endpoint.starts_with("https://"))
    {
        return Err(format!(
            "--endpoint must be an http or https URL, got '{endpoint}'"
        ));
    }
    let model = flags.value("--model");
    if let Some(model) = &model
        && model.trim().is_empty()
    {
        return Err("--model must not be empty".to_owned());
    }
    Ok(JevFlags {
        source,
        key_file,
        endpoint,
        model,
    })
}

/// The `--option` labels of `jev ask`, each with the condition it applies under.
fn parse_jev_options(values: Vec<String>) -> Result<Vec<(String, String)>, String> {
    if values.len() < 2 {
        return Err(
            "jev ask requires at least two --option <label>[=<when it applies>]".to_owned(),
        );
    }
    if values.len() > MAX_JEV_OPTIONS {
        return Err(format!(
            "jev ask accepts at most {MAX_JEV_OPTIONS} options, got {}",
            values.len()
        ));
    }
    let mut options: Vec<(String, String)> = Vec::new();
    for value in values {
        let (label, when) = match value.split_once('=') {
            Some((label, when)) => (label.trim().to_owned(), when.trim().to_owned()),
            None => (value.trim().to_owned(), String::new()),
        };
        if label.is_empty() {
            return Err("a --option label must not be empty".to_owned());
        }
        if options.iter().any(|(existing, _)| *existing == label) {
            return Err(format!("--option '{label}' was given more than once"));
        }
        options.push((label, when));
    }
    Ok(options)
}

/// A provider id is the worker's id, such as `openai`. Blank is a usage error;
/// the worker decides whether the id names an API-key provider.
fn provider_id(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("--provider must not be empty".to_owned());
    }
    Ok(value.to_owned())
}

/// `--from-env` names a variable. The name is checked here so a typo fails
/// before the process environment is read, and the value is never parsed as
/// part of the command line.
fn env_var_name(value: &str) -> Result<String, String> {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return Err("--from-env requires a variable name".to_owned());
    };
    if !(first.is_ascii_alphabetic() || first == '_')
        || chars.any(|character| !(character.is_ascii_alphanumeric() || character == '_'))
    {
        return Err(format!(
            "'{value}' is not an environment variable name; --from-env takes a name such as \
             OPENAI_API_KEY"
        ));
    }
    Ok(value.to_owned())
}

/// The `session` sub-verbs: `archive` keeps a session and its checkouts,
/// `delete` removes it permanently.
fn parse_session(flags: &mut FlagSet, rest: &[String]) -> Result<Verb, String> {
    let Some(sub_verb) = rest.first() else {
        return Err("session requires 'archive' or 'delete'".to_owned());
    };
    flags.verb = format!("session {sub_verb}");
    match sub_verb.as_str() {
        "archive" => {
            let request_id = parse_request_id(flags)?;
            let session = one_session_id(flags, rest)?;
            Ok(Verb::SessionArchive {
                session,
                yes: flags.flag("--yes"),
                request_id,
            })
        }
        "delete" => {
            let request_id = parse_request_id(flags)?;
            let session = one_session_id(flags, rest)?;
            let force = flags.flag("--force");
            let yes = flags.flag("--yes");
            if force && !yes {
                return Err(
                    "session delete --force discards dirty or locked worktrees; pass --yes to \
                     confirm"
                        .to_owned(),
                );
            }
            Ok(Verb::SessionDelete {
                session,
                force,
                yes,
                request_id,
            })
        }
        other => Err(format!(
            "unknown session sub-verb '{other}'; use archive or delete"
        )),
    }
}

/// The `project` sub-verbs: the reads addressed by any project member session,
/// the direction to a delegated child's active run, the child control
/// addressed by a task id the snapshot names, the project-scoped `archive` and
/// `delete`, and the `worktrees`/`worktree` verbs that read and act on the
/// checkouts the snapshot records.
fn parse_fleet(flags: &mut FlagSet, rest: &[String]) -> Result<Verb, String> {
    let Some(sub_verb) = rest.first() else {
        return Err(
            "fleet requires 'list', 'enroll-worker', 'retire', 'devices', 'pair-device', \
             'revoke-device', or 'rotate-keys'"
                .to_owned(),
        );
    };
    flags.verb = format!("fleet {sub_verb}");
    match sub_verb.as_str() {
        "list" => {
            if rest.len() > 1 {
                return Err("fleet list takes no positional arguments".to_owned());
            }
            Ok(Verb::FleetList)
        }
        "enroll-worker" => {
            let label = flags.value("--label");
            let ttl_secs = match flags.value("--ttl") {
                Some(raw) => raw
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --ttl '{raw}'; expected seconds"))?,
                None => 900,
            };
            Ok(Verb::FleetEnrollWorker { label, ttl_secs })
        }
        "retire" => {
            let Some(raw_id) = rest.get(1) else {
                return Err("fleet retire requires a <worker-id>".to_owned());
            };
            let worker_id = raw_id
                .parse::<loom_core::WorkerId>()
                .map_err(|_| format!("invalid worker id '{raw_id}'"))?;
            Ok(Verb::FleetRetireWorker { worker_id })
        }
        "devices" => Ok(Verb::FleetDevices),
        "pair-device" => {
            let ttl_secs = match flags.value("--ttl") {
                Some(raw) => raw
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --ttl '{raw}'; expected seconds"))?,
                None => 600,
            };
            Ok(Verb::FleetPairDevice { ttl_secs })
        }
        "revoke-device" => {
            let Some(raw_id) = rest.get(1) else {
                return Err("fleet revoke-device requires a <device-id>".to_owned());
            };
            let device_id = raw_id
                .parse::<loom_core::DeviceId>()
                .map_err(|_| format!("invalid device id '{raw_id}'"))?;
            Ok(Verb::FleetRevokeDevice { device_id })
        }
        "rotate-keys" => Ok(Verb::FleetRotateKeys),
        other => Err(format!(
            "unknown fleet sub-verb '{other}'; use list, enroll-worker, retire, devices, \
             pair-device, revoke-device, or rotate-keys"
        )),
    }
}

fn parse_pair(flags: &mut FlagSet, rest: &[String]) -> Result<Verb, String> {
    let Some(link) = rest.first() else {
        return Err("pair requires a pairing link (#join=...&enroll=...)".to_owned());
    };
    let device_name = flags.value("--device-name");
    Ok(Verb::Pair {
        link: link.clone(),
        device_name,
    })
}

fn parse_project(flags: &mut FlagSet, rest: &[String]) -> Result<Verb, String> {
    let Some(sub_verb) = rest.first() else {
        return Err(
            "project requires 'get', 'tree', 'tasks', 'children', 'messages', 'send', \
             'child', 'archive', 'delete', 'migrate', 'worktrees', 'worktree', or 'models'"
                .to_owned(),
        );
    };
    flags.verb = format!("project {sub_verb}");
    match sub_verb.as_str() {
        "get" | "tree" | "tasks" | "children" => {
            let session = one_session_id(flags, rest)?;
            match sub_verb.as_str() {
                "get" => Ok(Verb::ProjectGet { session }),
                "tree" => Ok(Verb::ProjectTree { session }),
                "tasks" => Ok(Verb::ProjectTasks { session }),
                _ => Ok(Verb::ProjectChildren { session }),
            }
        }
        "messages" => {
            let session = one_session_id(flags, rest)?;
            let after = match flags.value("--after") {
                Some(value) => Some(value.parse::<u64>().map_err(|_| {
                    format!("--after must be a project message sequence, got '{value}'")
                })?),
                None => None,
            };
            let limit = match flags.value("--limit") {
                None => DEFAULT_MESSAGE_LIMIT,
                Some(value) => {
                    let limit = value
                        .parse::<u32>()
                        .map_err(|_| format!("--limit must be a message count, got '{value}'"))?;
                    if !(1..=MAX_MESSAGE_LIMIT).contains(&limit) {
                        return Err(format!(
                            "--limit must be between 1 and {MAX_MESSAGE_LIMIT}, got {limit}"
                        ));
                    }
                    limit
                }
            };
            Ok(Verb::ProjectMessages {
                session,
                after,
                limit,
            })
        }
        "send" => {
            let request_id = parse_request_id(flags)?;
            let session = one_session_id(flags, rest)?;
            let text = match (flags.value("--text"), flags.value("--text-file")) {
                (Some(_), Some(_)) => {
                    return Err("project send accepts --text or --text-file, not both".to_owned());
                }
                (Some(text), None) => text,
                (None, Some(path)) => read_input_file("text", &path)?,
                (None, None) => {
                    return Err(
                        "project send requires --text <text> or --text-file <path>".to_owned()
                    );
                }
            };
            Ok(Verb::ProjectSend {
                session,
                text,
                request_id,
            })
        }
        "child" => {
            let Some(action_word) = rest.get(1) else {
                return Err("project child requires pause, resume, interrupt, or cancel".to_owned());
            };
            let action = match action_word.as_str() {
                "pause" => ProjectChildAction::Pause,
                "resume" => ProjectChildAction::Resume,
                "interrupt" => ProjectChildAction::Interrupt,
                "cancel" => ProjectChildAction::Cancel,
                other => {
                    return Err(format!(
                        "unknown project child action '{other}'; use pause, resume, interrupt, or \
                         cancel"
                    ));
                }
            };
            flags.verb = format!("project child {}", action.word());
            let Some(task) = rest.get(2) else {
                return Err(format!("{} requires a <task-id>", flags.verb));
            };
            if rest.len() > 3 {
                return Err(format!(
                    "{} takes one task id, got '{}'",
                    flags.verb, rest[3]
                ));
            }
            Ok(Verb::ProjectChild {
                session: parse_session_ref("session id", &flags.required("--session")?)?,
                task: parse_id("task id", task)?,
                action,
                request_id: parse_request_id(flags)?,
            })
        }
        "archive" => Ok(Verb::ProjectArchive {
            session: one_session_id(flags, rest)?,
            request_id: parse_request_id(flags)?,
        }),
        "delete" => {
            let request_id = parse_request_id(flags)?;
            let session = one_session_id(flags, rest)?;
            let force = flags.flag("--force");
            let yes = flags.flag("--yes");
            if force && !yes {
                return Err(
                    "project delete --force discards dirty or locked worktrees; pass --yes to \
                     confirm"
                        .to_owned(),
                );
            }
            Ok(Verb::ProjectDelete {
                session,
                force,
                yes,
                request_id,
            })
        }
        "migrate" => {
            let session = one_session_id(flags, rest)?;
            let to = flags.value("--to");
            let to_token_file = flags.value("--to-token-file").map(PathBuf::from);
            let to_workspace = match flags.value("--to-workspace") {
                Some(value) => Some(parse_id("workspace id", &value)?),
                None => None,
            };
            let dry_run = flags.flag("--dry-run");
            let acknowledge_local_state = flags.flag("--acknowledge-local-state");
            let keep_source = flags.flag("--keep-source");
            if to.is_none() && !dry_run {
                return Err("project migrate requires --to <url>, or --dry-run".to_owned());
            }
            Ok(Verb::ProjectMigrate {
                session,
                args: MigrateArgs {
                    to,
                    to_token_file,
                    to_workspace,
                    dry_run,
                    acknowledge_local_state,
                    keep_source,
                },
            })
        }
        "worktrees" => Ok(Verb::ProjectWorktrees {
            session: one_session_id(flags, rest)?,
        }),
        "worktree" => parse_project_worktree(flags, rest),
        "models" => parse_project_models(flags, rest),
        other => Err(format!(
            "unknown project sub-verb '{other}'; use get, tree, tasks, children, messages, send, \
             child, archive, delete, migrate, worktrees, worktree, or models"
        )),
    }
}

/// The `project models` sub-verbs: `get` and `set`.
fn parse_project_models(flags: &mut FlagSet, rest: &[String]) -> Result<Verb, String> {
    let Some(sub_verb) = rest.get(1) else {
        return Err("project models requires 'get' or 'set'".to_owned());
    };
    flags.verb = format!("project models {sub_verb}");
    match sub_verb.as_str() {
        "get" => Ok(Verb::ProjectModelsGet {
            session: one_session_id(flags, rest)?,
        }),
        "set" => {
            let request_id = parse_request_id(flags)?;
            let session = one_session_id(flags, rest)?;
            let changes = parse_child_model_changes(flags, true)?;
            if changes.is_empty() {
                return Err(
                    "project models set requires --child-model, --no-child-model, \
                     --child-model-for, --unset-kind, or --clear"
                        .to_owned(),
                );
            }
            Ok(Verb::ProjectModelsSet {
                session,
                changes,
                request_id,
            })
        }
        other => Err(format!(
            "unknown project models sub-verb '{other}'; use get or set"
        )),
    }
}

/// The `project worktree` sub-verbs: `get`, `diff`, `integrate`, and `cleanup`.
fn parse_project_worktree(flags: &mut FlagSet, rest: &[String]) -> Result<Verb, String> {
    let Some(sub_verb) = rest.get(1) else {
        return Err(
            "project worktree requires 'get', 'diff', 'integrate', or 'cleanup'".to_owned(),
        );
    };
    flags.verb = format!("project worktree {sub_verb}");
    match sub_verb.as_str() {
        "get" => {
            let session = one_session_id(flags, rest)?;
            Ok(Verb::ProjectWorktreeGet {
                session,
                task: parse_id("task id", &flags.required("--task")?)?,
            })
        }
        "diff" => {
            let session = one_session_id(flags, rest)?;
            Ok(Verb::ProjectWorktreeDiff {
                session,
                task: parse_id("task id", &flags.required("--task")?)?,
            })
        }
        "integrate" => {
            let request_id = parse_request_id(flags)?;
            let session = one_session_id(flags, rest)?;
            let task = flags.required("--task")?;
            Ok(Verb::ProjectWorktreeIntegrate {
                session,
                task: parse_id("task id", &task)?,
                expected_parent_revision: flags.value("--expected-parent-revision"),
                request_id,
            })
        }
        "cleanup" => parse_worktree_cleanup(flags, rest),
        other => Err(format!(
            "unknown project worktree sub-verb '{other}'; use get, diff, integrate, or cleanup"
        )),
    }
}

/// `project worktree cleanup`: the explicit disposition of one checkout.
fn parse_worktree_cleanup(flags: &mut FlagSet, rest: &[String]) -> Result<Verb, String> {
    flags.verb = "project worktree cleanup".to_owned();
    let request_id = parse_request_id(flags)?;
    let session = one_session_id(flags, rest)?;
    let task = flags.required("--task")?;
    let keep = flags.flag("--keep");
    let remove = flags.flag("--remove");
    let discard = flags.flag("--discard");
    let disposition = match (keep, remove, discard) {
        (true, false, false) => WorktreeDisposition::Keep,
        (false, true, false) => WorktreeDisposition::Remove,
        (false, false, true) => WorktreeDisposition::Discard,
        (false, false, false) => {
            return Err(
                "project worktree cleanup requires --keep, --remove, or --discard".to_owned(),
            );
        }
        _ => {
            return Err(
                "project worktree cleanup accepts one of --keep, --remove, or --discard".to_owned(),
            );
        }
    };
    if disposition == WorktreeDisposition::Discard && !flags.flag("--yes") {
        return Err(
            "project worktree cleanup --discard throws away uncommitted changes; pass --yes to \
             confirm"
                .to_owned(),
        );
    }
    Ok(Verb::ProjectWorktreeCleanup {
        session,
        task: parse_id("task id", &task)?,
        disposition,
        request_id,
    })
}

/// The single positional id a sub-verb takes, after the words its own name
/// already spells.
fn one_session_id(flags: &FlagSet, rest: &[String]) -> Result<SessionRef, String> {
    let words = flags.verb.split(' ').count();
    let Some(session) = rest.get(words - 1) else {
        return Err(format!("{} requires a <session-id>", flags.verb));
    };
    if rest.len() > words {
        return Err(format!(
            "{} takes one session id, got '{}'",
            flags.verb, rest[words]
        ));
    }
    parse_session_ref("session id", session)
}

/// The flags of `run`, which is the one verb whose flags interact: the task and
/// the name default feed each other, and the two attach flags share `--path`.
fn parse_run(flags: &mut FlagSet) -> Result<RunArgs, String> {
    let workspace = flags.required("--workspace")?;
    let task = match (flags.value("--task"), flags.value("--task-file")) {
        (Some(_), Some(_)) => {
            return Err("run accepts --task or --task-file, not both".to_owned());
        }
        (Some(task), None) => task,
        (None, Some(path)) => read_input_file("task", &path)?,
        (None, None) => return Err("run requires --task <text> or --task-file <path>".to_owned()),
    };
    let name = match flags.value("--name") {
        Some(name) => name,
        None => derived_name(&task),
    };
    if name.trim().is_empty() {
        return Err("--name must not be empty".to_owned());
    }
    let model = flags.value("--model").map(ModelId::new);

    let repository = flags.value("--repo");
    let directory = flags.value("--as-directory");
    let path = flags.value("--path");
    let revision = flags.value("--revision");
    if repository.is_some() && directory.is_some() {
        return Err("run accepts --repo or --as-directory, not both".to_owned());
    }
    if revision.is_some() && repository.is_none() {
        return Err("--revision only applies to --repo".to_owned());
    }
    if path.is_some() && repository.is_none() && directory.is_none() {
        return Err("--path requires --repo or --as-directory".to_owned());
    }
    let attach = |source: String, revision: Option<String>| -> Result<Attach, String> {
        let path = match &path {
            Some(path) => path.clone(),
            None => default_attach_path(&source).ok_or_else(|| {
                format!(
                    "'{source}' has no final path component; pass --path <path> to name the \
                     session path it lands at"
                )
            })?,
        };
        Ok(Attach {
            source,
            path,
            revision,
        })
    };
    let repository = repository
        .map(|source| attach(source, revision))
        .transpose()?;
    let directory = directory.map(|source| attach(source, None)).transpose()?;

    let approval = match flags.value("--approval-policy").as_deref() {
        None => None,
        Some("default") => Some(ApprovalPreset::Default),
        Some("auto") => Some(ApprovalPreset::Auto),
        Some(other) => {
            return Err(format!(
                "--approval-policy must be default or auto, got '{other}'"
            ));
        }
    };
    let request_id = parse_request_id(flags)?;
    let project = flags
        .value("--project")
        .map(|project| parse_session_ref("project session id", &project))
        .transpose()?;
    let child_models = parse_child_model_changes(flags, false)?;
    Ok(RunArgs {
        workspace: parse_id("workspace id", &workspace)?,
        task,
        name,
        model,
        repository,
        directory,
        approval,
        request_id,
        new: flags.flag("--new"),
        project,
        child_models,
    })
}

/// The child model flags of `run` and `project models set`. Only `project
/// models set` removes entries, so `removals` gates `--no-child-model`,
/// `--unset-kind`, and `--clear`.
fn parse_child_model_changes(
    flags: &mut FlagSet,
    removals: bool,
) -> Result<ChildModelChanges, String> {
    let model = |raw: &str, flag: &str| {
        loom_core::normalize_child_model_id(raw)
            .map_err(|error| format!("{flag}: {}", error.message))
    };
    let kind = |raw: &str, flag: &str| {
        loom_core::normalize_child_model_kind(raw)
            .map_err(|error| format!("{flag}: {}", error.message))
    };
    let mut changes = ChildModelChanges::default();
    let defaults = flags.values("--child-model");
    if defaults.len() > 1 {
        return Err("--child-model may be given once".to_owned());
    }
    if let Some(default_model) = defaults.first() {
        changes.default_model = Some(Some(model(default_model, "--child-model")?));
    }
    for entry in flags.values("--child-model-for") {
        let Some((raw_kind, raw_model)) = entry.split_once('=') else {
            return Err(format!(
                "--child-model-for takes <kind>=<model-id>, got '{entry}'"
            ));
        };
        let entry_kind = kind(raw_kind, "--child-model-for")?;
        if changes
            .set_kinds
            .iter()
            .any(|(existing, _)| *existing == entry_kind)
        {
            return Err(format!(
                "--child-model-for names kind '{entry_kind}' more than once"
            ));
        }
        let entry_model = model(raw_model, "--child-model-for")?;
        changes.set_kinds.push((entry_kind, entry_model));
    }
    if removals {
        if flags.flag("--no-child-model") {
            if changes.default_model.is_some() {
                return Err("--child-model and --no-child-model exclude each other".to_owned());
            }
            changes.default_model = Some(None);
        }
        for raw in flags.values("--unset-kind") {
            let unset = kind(&raw, "--unset-kind")?;
            if changes.set_kinds.iter().any(|(set, _)| *set == unset) {
                return Err(format!(
                    "kind '{unset}' is both set and unset; pass one of them"
                ));
            }
            changes.unset_kinds.push(unset);
        }
        changes.clear = flags.flag("--clear");
    }
    Ok(changes)
}

/// Reads the task file or the direction text file as UTF-8, dropping one
/// trailing line ending.
///
/// Exactly one newline is removed, so a file that ends with `\n` and one that
/// ends with `\r\n` produce the same text, and any further trailing whitespace
/// the author wrote is kept as part of it. `what` names the flag the file came
/// from, so the error names the flag the caller passed.
fn read_input_file(what: &str, path: &str) -> Result<String, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("could not read the {what} file '{path}': {error}"))?;
    Ok(match text.strip_suffix('\n') {
        Some(trimmed) => trimmed.strip_suffix('\r').unwrap_or(trimmed).to_owned(),
        None => text,
    })
}

/// The session name a task derives when `--name` is absent: the task's first six
/// whitespace-separated words, at most 48 characters, without trailing
/// whitespace, and `loom-cli run` when the task has no words.
pub(crate) fn derived_name(task: &str) -> String {
    let mut name = String::new();
    for word in task.split_whitespace().take(NAME_WORDS) {
        if !name.is_empty() {
            name.push(' ');
        }
        name.push_str(word);
    }
    let bounded = name.chars().take(NAME_MAX_CHARS).collect::<String>();
    let bounded = bounded.trim_end();
    if bounded.is_empty() {
        NAME_FALLBACK.to_owned()
    } else {
        bounded.to_owned()
    }
}

/// The session path an attach source lands at when `--path` is absent: the
/// source's final path component, without a trailing `.git`.
pub(crate) fn default_attach_path(source: &str) -> Option<String> {
    let trimmed = source.trim_end_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or_default();
    let last = last.strip_suffix(".git").unwrap_or(last);
    if last.is_empty() || last == "." || last == ".." {
        return None;
    }
    Some(last.to_owned())
}

fn optional_id<T: FromStr>(value: Option<String>) -> Result<Option<T>, String> {
    match value {
        Some(value) => Ok(Some(parse_id("workspace id", &value)?)),
        None => Ok(None),
    }
}

fn no_positionals(verb: &str, rest: &[String]) -> Result<(), String> {
    match rest.first() {
        Some(extra) => Err(format!(
            "'{verb}' takes no positional argument, got '{extra}'"
        )),
        None => Ok(()),
    }
}

/// The worker URL, with the flag winning over the environment and
/// [`DEFAULT_CONNECT_URL`] filling in when neither names one.
///
/// `parse` deliberately leaves the environment alone so parsing is a pure
/// function of its arguments; the binary applies this once, beside the token
/// file fallback, and stores the result in the invocation before the verb runs,
/// so the URL a cursor file is scoped to is the one that was connected to. An
/// empty or whitespace-only environment value is treated as unset, so it never
/// produces an unusable link.
pub fn resolve_connect(flag: Option<String>, environment: Option<String>) -> String {
    flag.or_else(|| environment.filter(|url| !url.trim().is_empty()))
        .unwrap_or_else(|| DEFAULT_CONNECT_URL.to_owned())
}

/// Where a command reads its bearer token.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TokenFile {
    pub path: PathBuf,
    /// The worker URL the path was derived from, or `None` when the caller named
    /// the file. A read error names it, so a missing default says which URL it
    /// was derived for.
    pub derived_for: Option<String>,
}

/// The token file, in the precedence the contract documents: `--token-file`,
/// then `LOOM_TOKEN_FILE`, then the path derived from the connected URL inside
/// `state_directory`.
///
/// The derived path is `<state directory>/<host>_<port>/token`, which is exactly
/// where a standalone worker stores the token of the instance bound to that
/// address: [`loom_core::instance_dir`] names the instance directory by
/// [`loom_core::bind_key`], and [`loom_core::token_path`] is `token` inside it.
/// The host and port come from the URL's authority, with `ws` defaulting to port
/// 80 and `wss` to 443, and the key applies the same transform `bind_key` does
/// to a socket address, so `ws://127.0.0.1:8765/ws` reads
/// `<state directory>/127.0.0.1_8765/token`.
///
/// A blank environment value is treated as unset, like `LOOM_URL`, so an empty
/// variable falls through to the derived path instead of naming no file.
pub fn resolve_token_file(
    flag: Option<PathBuf>,
    environment: Option<PathBuf>,
    home: Option<&Path>,
    state_directory: &Path,
    connect: &str,
) -> Result<TokenFile, String> {
    if let Some(path) = flag {
        return Ok(TokenFile {
            path: expand_home(path, home),
            derived_for: None,
        });
    }
    if let Some(path) = environment.filter(|path| !path.as_os_str().is_empty()) {
        return Ok(TokenFile {
            path: expand_home(path, home),
            derived_for: None,
        });
    }
    let (host, port) = ws_authority(connect).ok_or_else(|| {
        format!(
            "could not derive a token file from the worker URL '{connect}': it has no host and \
             port, so pass --token-file <path> or set LOOM_TOKEN_FILE"
        )
    })?;
    let instance = state_directory.join(authority_key(&host, port));
    Ok(TokenFile {
        path: loom_core::token_path(&instance),
        derived_for: Some(connect.to_owned()),
    })
}

/// The host and port of a `ws://` or `wss://` URL, using the scheme's default
/// port when the URL has none.
///
/// The CLI has no URL crate, so this reads the one part it needs: everything
/// between `scheme://` and the first `/`, `?`, or `#`, minus any user
/// information. `None` means the URL names no authority this client can address,
/// and the caller reports that instead of guessing a token path.
pub(crate) fn ws_authority(url: &str) -> Option<(String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    let default_port = match scheme.trim().to_ascii_lowercase().as_str() {
        "ws" => 80,
        "wss" => 443,
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let authority = authority.trim();
    if authority.is_empty() {
        return None;
    }
    // An IPv6 literal is bracketed, so its port follows the closing bracket.
    if let Some(bracketed) = authority.strip_prefix('[') {
        let (host, tail) = bracketed.split_once(']')?;
        let port = match tail {
            "" => default_port,
            tail => tail.strip_prefix(':')?.parse().ok()?,
        };
        return Some((format!("[{host}]"), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => Some((host.to_owned(), port.parse().ok()?)),
        Some(_) => None,
        None => Some((authority.to_owned(), default_port)),
    }
}

/// The instance-directory key of a host and port: the same transform
/// [`loom_core::bind_key`] applies to a socket address, so a hostname maps the
/// same way a literal address does.
pub(crate) fn authority_key(host: &str, port: u16) -> String {
    format!("{host}:{port}")
        .chars()
        .filter(|value| !matches!(value, '[' | ']'))
        .map(|value| if value == ':' { '_' } else { value })
        .collect()
}

/// Whether `host` names a loopback address, so a worker the URL names runs on
/// this machine. An IPv6 literal arrives bracketed from [`ws_authority`].
pub(crate) fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
    host == "localhost"
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|address| address.is_loopback())
}

/// Expands a leading `~/` (or a bare `~`) with `home`. Any other path, including
/// `~user` and a path with no `~` at all, is returned unchanged, and a path whose
/// home is unknown is returned unchanged as well so the error names what the
/// caller wrote.
pub(crate) fn expand_home(path: PathBuf, home: Option<&Path>) -> PathBuf {
    let mut components = path.components();
    if !matches!(components.next(), Some(Component::Normal(first)) if first == "~") {
        return path;
    }
    let Some(home) = home else {
        return path;
    };
    components.fold(home.to_path_buf(), |expanded, component| {
        expanded.join(component)
    })
}

fn parse_format(value: Option<String>) -> Result<Format, String> {
    match value.as_deref() {
        None | Some("text") => Ok(Format::Text),
        Some("jsonl") => Ok(Format::Jsonl),
        Some(other) => Err(format!("--format must be text or jsonl, got '{other}'")),
    }
}

fn parse_max_bytes(value: Option<String>) -> Result<usize, String> {
    match value {
        None => Ok(DEFAULT_MAX_BYTES),
        Some(value) => {
            let bytes = value
                .parse::<usize>()
                .map_err(|_| format!("--max-bytes must be a byte count, got '{value}'"))?;
            if bytes < MIN_MAX_BYTES {
                return Err(format!(
                    "--max-bytes must be at least {MIN_MAX_BYTES} bytes, got {bytes}"
                ));
            }
            Ok(bytes)
        }
    }
}
