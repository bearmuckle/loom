//! Server-to-client notifications for a followed session.
//!
//! A client follows a session by subscribing to its events resource
//! (`resources/subscribe` on `loom://sessions/<id>/events`) and reading the
//! server-to-client stream: the SSE stream of `GET /mcp` over streamable HTTP,
//! or stdout over stdio. While a session is followed, a watcher runs the
//! bounded `loom-cli wait` verb against the worker and emits one
//! `notifications/message` when the run blocks on an approval or a question and
//! one when it reaches a terminal state, plus
//! `notifications/resources/updated` for the subscribed uri.
//!
//! Polling `status` and the event resources stays valid and is the documented
//! fallback whenever a notification is missed, because a notification is only
//! delivered to a stream that is attached at the time it is published.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::runner;
use crate::tools::MAX_WAIT_TIMEOUT_SECS;

/// The `level` a blocked notification reports.
pub const BLOCKED_LEVEL: &str = "warning";
/// The `level` a terminal notification reports.
pub const TERMINAL_LEVEL: &str = "info";
/// The `level` a watcher that gave up reports.
pub const ERROR_LEVEL: &str = "error";
/// The syslog-style `logger` name every session notification carries.
pub const LOGGER: &str = "loom.session";
/// The most sessions one MCP session may follow at once.
pub const MAX_SUBSCRIPTIONS: usize = 64;
/// The bound of one `loom-cli wait` round inside a watcher, in seconds.
const WATCH_TIMEOUT_SECS: u64 = MAX_WAIT_TIMEOUT_SECS;
/// How long a watcher waits after a round that reported nothing, or after a
/// session it follows has no active run to observe.
const IDLE_SLEEP: Duration = Duration::from_secs(1);
/// How long a watcher waits before asking again about a decision that is still
/// pending, so one blocked episode is reported once and a person's decision is
/// still noticed promptly.
const BLOCKED_SLEEP: Duration = Duration::from_secs(2);
/// How long a watcher waits after a failed round.
const FAILURE_SLEEP: Duration = Duration::from_secs(5);
/// Consecutive failed rounds after which a watcher reports and gives up.
const MAX_FAILURES: u32 = 5;

/// The MCP logging levels, in increasing severity.
const LEVELS: &[&str] = &[
    "debug",
    "info",
    "notice",
    "warning",
    "error",
    "critical",
    "alert",
    "emergency",
];

/// The severity of an MCP logging level, or `None` for an unknown word.
pub fn severity_of(level: &str) -> Option<usize> {
    LEVELS.iter().position(|known| *known == level)
}

/// Whether `level` reaches a client that asked for `minimum`.
pub fn level_allowed(minimum: Option<&str>, level: &str) -> bool {
    let Some(minimum) = minimum.and_then(severity_of) else {
        return true;
    };
    severity_of(level).is_none_or(|severity| severity >= minimum)
}

/// One attached server-to-client stream. Dropping it detaches the stream, which
/// is what happens when an SSE client disconnects.
pub struct SinkHandle {
    hub: Arc<Hub>,
    client: String,
    sink: u64,
}

impl Drop for SinkHandle {
    fn drop(&mut self) {
        self.hub.detach(&self.client, self.sink);
    }
}

#[derive(Default)]
struct Client {
    /// The server-to-client streams currently attached for this MCP session.
    sinks: Vec<(u64, mpsc::UnboundedSender<Value>)>,
    /// The watcher of every followed session, by session id.
    subscriptions: HashMap<String, JoinHandle<()>>,
    /// The minimum logging level the client asked for, when it asked.
    minimum_level: Option<String>,
}

/// The MCP sessions that follow worker sessions, and the watchers behind them.
pub struct Hub {
    clients: Mutex<HashMap<String, Client>>,
    next_sink: AtomicU64,
}

impl Default for Hub {
    fn default() -> Self {
        Self::new()
    }
}

impl Hub {
    pub fn new() -> Self {
        Self {
            clients: Mutex::new(HashMap::new()),
            next_sink: AtomicU64::new(1),
        }
    }

    /// A poisoned lock only means a previous holder panicked mid-update; the map
    /// itself is still consistent enough to report this server's own state.
    fn state(&self) -> MutexGuard<'_, HashMap<String, Client>> {
        self.clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Attaches one server-to-client stream, so notifications for `client` are
    /// written to it until the returned handle is dropped.
    pub fn connect(self: &Arc<Self>, client: &str, tx: mpsc::UnboundedSender<Value>) -> SinkHandle {
        let sink = self.next_sink.fetch_add(1, Ordering::Relaxed);
        self.state()
            .entry(client.to_owned())
            .or_default()
            .sinks
            .push((sink, tx));
        SinkHandle {
            hub: Arc::clone(self),
            client: client.to_owned(),
            sink,
        }
    }

    fn detach(&self, client: &str, sink: u64) {
        let mut state = self.state();
        let Some(entry) = state.get_mut(client) else {
            return;
        };
        entry.sinks.retain(|(id, _)| *id != sink);
        if entry.sinks.is_empty() && entry.subscriptions.is_empty() {
            state.remove(client);
        }
    }

    /// Whether any server-to-client stream is attached for `client`.
    pub fn is_connected(&self, client: &str) -> bool {
        self.state()
            .get(client)
            .is_some_and(|entry| !entry.sinks.is_empty())
    }

    /// Records the minimum logging level `client` asked for.
    pub fn set_level(&self, client: &str, level: &str) {
        if let Some(entry) = self.state().get_mut(client) {
            entry.minimum_level = Some(level.to_owned());
        }
    }

    /// The sessions `client` follows, in a stable order.
    pub fn followed(&self, client: &str) -> Vec<String> {
        let mut followed = self
            .state()
            .get(client)
            .map(|entry| entry.subscriptions.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        followed.sort();
        followed
    }

    /// Writes one notification to every stream attached for `client`.
    ///
    /// A client that asked for a higher minimum logging level never receives a
    /// notification below it, and one with no attached stream receives nothing:
    /// the notification is dropped, which is why polling stays the fallback.
    pub fn publish(&self, client: &str, notification: &Value) {
        let level = notification
            .get("params")
            .and_then(|params| params.get("level"))
            .and_then(Value::as_str);
        let mut delivered = 0usize;
        {
            let state = self.state();
            let Some(entry) = state.get(client) else {
                return;
            };
            if let Some(level) = level
                && !level_allowed(entry.minimum_level.as_deref(), level)
            {
                return;
            }
            for (_, tx) in &entry.sinks {
                if tx.send(notification.clone()).is_ok() {
                    delivered += 1;
                }
            }
        }
        if delivered == 0 {
            log::debug!(
                "dropping a notification for MCP session '{client}': no server-to-client stream is \
                 attached"
            );
        }
    }

    /// Starts following `session` for `client`, or reports that it already is.
    ///
    /// Following needs an attached server-to-client stream, because that stream
    /// is the only way a notification reaches the client.
    pub fn subscribe(
        self: &Arc<Self>,
        config: &Config,
        client: &str,
        session: &str,
    ) -> Result<bool, String> {
        let mut state = self.state();
        let Some(entry) = state.get_mut(client) else {
            return Err(no_stream_message());
        };
        if entry.sinks.is_empty() {
            return Err(no_stream_message());
        }
        if entry.subscriptions.contains_key(session) {
            return Ok(false);
        }
        if entry.subscriptions.len() >= MAX_SUBSCRIPTIONS {
            return Err(format!(
                "this MCP session already follows {MAX_SUBSCRIPTIONS} sessions; call \
                 resources/unsubscribe on one it no longer needs"
            ));
        }
        let hub = Arc::clone(self);
        let config = config.clone();
        let client = client.to_owned();
        let session = session.to_owned();
        let followed = session.clone();
        let task = tokio::spawn(async move { watch(hub, config, client, session).await });
        entry.subscriptions.insert(followed, task);
        Ok(true)
    }

    /// Stops following `session` for `client`; `Err` when it was not followed.
    pub fn unsubscribe(&self, client: &str, session: &str) -> Result<(), String> {
        let task = {
            let mut state = self.state();
            let Some(entry) = state.get_mut(client) else {
                return Err(not_followed_message(session));
            };
            entry
                .subscriptions
                .remove(session)
                .ok_or_else(|| not_followed_message(session))?
        };
        task.abort();
        Ok(())
    }

    /// Drops every stream and stops every watcher of one MCP session, which is
    /// what a `DELETE /mcp` asks for.
    pub fn drop_client(&self, client: &str) {
        let Some(entry) = self.state().remove(client) else {
            return;
        };
        for (_, task) in entry.subscriptions {
            task.abort();
        }
    }

    /// Removes one followed session without aborting the watcher that asks for
    /// it, so a watcher that reached a terminal state, or gave up, unlinks
    /// itself.
    fn retire(&self, client: &str, session: &str) {
        if let Some(entry) = self.state().get_mut(client) {
            entry.subscriptions.remove(session);
        }
    }
}

fn no_stream_message() -> String {
    "following a session needs a server-to-client stream: send initialize with \
     POST /mcp, keep the Mcp-Session-Id response header, and open GET /mcp with \
     Accept: text/event-stream and that header (or run this server with --stdio)"
        .to_owned()
}

fn not_followed_message(session: &str) -> String {
    format!("this MCP session does not follow '{session}'")
}

/// What one `loom-cli wait` round reported.
#[derive(Debug, Eq, PartialEq)]
pub enum Observation {
    /// The run waits on an approval or a question, identified by `key`.
    Blocked(String),
    /// The run reached a terminal state.
    Terminal,
    /// The run is still working, or the session has no run to observe.
    Working,
    /// The worker does not know the session, or refuses it in its state.
    Gone,
    /// The round failed with exit code `code`.
    Failed(i32, String),
}

/// Classifies one `wait` round by its exit code and its `--json` payload.
///
/// A blocked round is `3` and a terminal one is `0`, which is what
/// [`super::notify`]-style polling cannot tell apart from a plain success, so
/// the payload flags are checked too.
pub fn observation(exit_code: i32, data: &Value) -> Observation {
    match exit_code {
        0 if data.get("terminal").and_then(Value::as_bool) == Some(true) => Observation::Terminal,
        0 => Observation::Working,
        3 if data.get("blocked").and_then(Value::as_bool) == Some(true) => {
            Observation::Blocked(blocked_key(data))
        }
        3 => Observation::Failed(
            3,
            "wait reported a blocked exit code without a block".to_owned(),
        ),
        4 => Observation::Working,
        5 => Observation::Gone,
        code => Observation::Failed(
            code,
            format!("wait exited {code} without a state to report"),
        ),
    }
}

/// The identity of one blocked episode: the run, its attempt, and the tool call
/// or question it waits on. A later round with the same key is the same
/// episode, so it is not reported twice.
fn blocked_key(data: &Value) -> String {
    let field = |name: &str| match data.get(name) {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Null) | None => "-".to_owned(),
        Some(other) => other.to_string(),
    };
    format!(
        "{}|{}|{}|{}",
        field("state"),
        field("run_id"),
        field("attempt_id"),
        field("tool_call_id")
    )
}

fn message(event: &str, level: &str, data: &Value) -> Value {
    let mut payload = match data {
        Value::Object(map) => map.clone(),
        _ => serde_json::Map::new(),
    };
    payload.insert("event".to_owned(), json!(event));
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/message",
        "params": {
            "level": level,
            "logger": LOGGER,
            "data": Value::Object(payload),
        },
    })
}

/// The notification one blocked round reports: the run, the attempt, and the
/// tool call a person has to decide, never a credential.
pub fn blocked_notification(data: &Value) -> Value {
    message("blocked", BLOCKED_LEVEL, data)
}

/// The notification a terminal round reports, naming the outcome state.
pub fn terminal_notification(data: &Value) -> Value {
    message("terminal", TERMINAL_LEVEL, data)
}

/// The notification a session the worker does not report gets.
pub fn gone_notification(data: &Value) -> Value {
    message("gone", ERROR_LEVEL, data)
}

/// The notification a watcher that failed every round reports.
pub fn failure_notification(session: &str, exit_code: i32, failures: u32) -> Value {
    message(
        "watch_failed",
        ERROR_LEVEL,
        &json!({
            "session": session,
            "exit_code": exit_code,
            "failures": failures,
        }),
    )
}

/// The `notifications/resources/updated` a subscribed resource gets, so a client
/// that only handles resource updates re-reads the transcript.
pub fn updated_notification(uri: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/resources/updated",
        "params": { "uri": uri },
    })
}

/// The `loom-cli wait` round a watcher runs: bounded, and reporting at once on a
/// block or a terminal state.
fn wait_argv(session: &str) -> Vec<String> {
    vec![
        "wait".to_owned(),
        "--session".to_owned(),
        session.to_owned(),
        "--until".to_owned(),
        "terminal".to_owned(),
        "--timeout".to_owned(),
        WATCH_TIMEOUT_SECS.to_string(),
    ]
}

async fn wait_data(config: &Config, session: &str) -> (i32, Value) {
    let mut argv = wait_argv(session);
    argv.push("--json".to_owned());
    let execution = runner::run_verb(config, &argv).await;
    let data = execution
        .result
        .as_ref()
        .map(|outcome| outcome.data.clone())
        .unwrap_or(Value::Null);
    (execution.exit_code, data)
}

/// Watches one followed session until it reaches a terminal state, the worker
/// stops reporting it, or every round fails.
async fn watch(hub: Arc<Hub>, config: Config, client: String, session: String) {
    let uri = crate::resources::events_uri(&session);
    let mut blocked: Option<String> = None;
    let mut failures = 0u32;
    loop {
        let (exit_code, data) = wait_data(&config, &session).await;
        match observation(exit_code, &data) {
            Observation::Blocked(key) => {
                if blocked.as_deref() != Some(key.as_str()) {
                    blocked = Some(key);
                    hub.publish(&client, &blocked_notification(&data));
                    hub.publish(&client, &updated_notification(&uri));
                }
                tokio::time::sleep(BLOCKED_SLEEP).await;
            }
            Observation::Terminal => {
                hub.publish(&client, &terminal_notification(&data));
                hub.publish(&client, &updated_notification(&uri));
                hub.retire(&client, &session);
                return;
            }
            Observation::Working => {
                blocked = None;
                tokio::time::sleep(IDLE_SLEEP).await;
            }
            Observation::Gone => {
                hub.publish(&client, &gone_notification(&data));
                hub.retire(&client, &session);
                return;
            }
            Observation::Failed(code, _) => {
                failures += 1;
                if failures >= MAX_FAILURES {
                    hub.publish(&client, &failure_notification(&session, code, failures));
                    hub.retire(&client, &session);
                    return;
                }
                tokio::time::sleep(FAILURE_SLEEP).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Secret;

    fn config() -> Config {
        Config {
            connect: "ws://127.0.0.1:1/ws".to_owned(),
            token: Secret::new("token".to_owned()).unwrap(),
            ca_file: None,
            allow_insecure_remote: false,
            max_frame_bytes: None,
            bind: "127.0.0.1:8766".parse().unwrap(),
            tls: None,
            read_only: false,
            allow_mutating: false,
            allowed_hosts: Vec::new(),
        }
    }

    fn blocked_data() -> Value {
        json!({
            "session": "55555555-5555-4555-8555-555555555555",
            "until": "terminal",
            "run_id": "22222222-2222-4222-8222-222222222222",
            "state": "awaiting_approval",
            "attempt_id": "33333333-3333-4333-8333-333333333331",
            "tool_call_id": "44444444-4444-4444-8444-444444444444",
            "approve_command": "loom-cli approve --run r --tool-call t",
            "blocked": true,
            "terminal": false,
        })
    }

    #[test]
    fn a_round_is_classified_by_its_exit_code_and_its_payload() {
        let blocked = blocked_data();
        assert_eq!(
            observation(3, &blocked),
            Observation::Blocked(
                "awaiting_approval|22222222-2222-4222-8222-222222222222|\
                 33333333-3333-4333-8333-333333333331|44444444-4444-4444-8444-444444444444"
                    .to_owned()
            )
        );
        assert_eq!(
            observation(
                0,
                &json!({ "state": "completed", "terminal": true, "blocked": false })
            ),
            Observation::Terminal
        );
        assert_eq!(observation(4, &Value::Null), Observation::Working);
        assert_eq!(observation(0, &Value::Null), Observation::Working);
        assert_eq!(observation(5, &Value::Null), Observation::Gone);
        assert!(matches!(
            observation(3, &Value::Null),
            Observation::Failed(3, _)
        ));
        assert!(matches!(
            observation(7, &Value::Null),
            Observation::Failed(7, _)
        ));
    }

    #[test]
    fn one_blocked_episode_is_identified_by_its_run_and_decision() {
        let first = blocked_data();
        let mut second = first.clone();
        second["tool_call_id"] = json!("99999999-9999-4999-8999-999999999999");
        let mut decided = first.clone();
        decided["state"] = json!("needs_input");
        decided["tool_call_id"] = Value::Null;
        assert_eq!(blocked_key(&first), blocked_key(&first.clone()));
        assert_ne!(blocked_key(&first), blocked_key(&second));
        assert_ne!(blocked_key(&first), blocked_key(&decided));
    }

    #[test]
    fn notifications_name_the_event_the_level_and_the_decision() {
        let data = blocked_data();
        let blocked = blocked_notification(&data);
        assert_eq!(blocked["method"], "notifications/message");
        assert_eq!(blocked["params"]["level"], BLOCKED_LEVEL);
        assert_eq!(blocked["params"]["logger"], LOGGER);
        assert_eq!(blocked["params"]["data"]["event"], "blocked");
        assert_eq!(blocked["params"]["data"]["state"], "awaiting_approval");
        assert_eq!(
            blocked["params"]["data"]["tool_call_id"],
            "44444444-4444-4444-8444-444444444444"
        );
        assert_eq!(
            blocked["params"]["data"]["approve_command"],
            "loom-cli approve --run r --tool-call t"
        );

        let terminal = terminal_notification(&json!({ "state": "completed", "terminal": true }));
        assert_eq!(terminal["params"]["data"]["event"], "terminal");
        assert_eq!(terminal["params"]["level"], TERMINAL_LEVEL);

        assert_eq!(
            gone_notification(&json!({ "session": "s1" }))["params"]["data"]["event"],
            "gone"
        );
        assert_eq!(
            failure_notification("s1", 7, 5)["params"]["data"]["event"],
            "watch_failed"
        );
        assert_eq!(
            updated_notification("loom://sessions/s1/events")["params"]["uri"],
            "loom://sessions/s1/events"
        );
    }

    #[test]
    fn notifications_never_carry_a_credential() {
        let config = config();
        let token = config.token.expose().to_owned();
        let data = blocked_data();
        for notification in [
            blocked_notification(&data),
            terminal_notification(&data),
            gone_notification(&data),
            failure_notification("s1", 1, 5),
        ] {
            let serialized = notification.to_string();
            assert!(!serialized.contains(&token), "{serialized}");
            assert!(!serialized.contains("api_key"), "{serialized}");
            assert!(!serialized.contains("credential"), "{serialized}");
        }
    }

    #[test]
    fn a_minimum_logging_level_hides_lower_notifications() {
        assert!(level_allowed(None, BLOCKED_LEVEL));
        assert!(level_allowed(Some("debug"), BLOCKED_LEVEL));
        assert!(level_allowed(Some("warning"), BLOCKED_LEVEL));
        assert!(!level_allowed(Some("error"), BLOCKED_LEVEL));
        assert!(!level_allowed(Some("error"), TERMINAL_LEVEL));
        assert!(level_allowed(Some("error"), ERROR_LEVEL));
        assert!(level_allowed(Some("bogus"), BLOCKED_LEVEL));
    }

    #[tokio::test]
    async fn following_needs_an_attached_stream() {
        let hub = Arc::new(Hub::new());
        let error = hub
            .subscribe(&config(), "client", "s1")
            .expect_err("no stream is attached");
        assert!(error.contains("Mcp-Session-Id"), "{error}");

        let (tx, mut rx) = mpsc::unbounded_channel();
        let sink = hub.connect("client", tx);
        assert!(hub.is_connected("client"));
        hub.publish("client", &blocked_notification(&blocked_data()));
        let received = rx.recv().await.expect("the attached stream receives it");
        assert_eq!(received["params"]["data"]["event"], "blocked");

        // A notification published to a session with no stream is dropped, and
        // publishing to an unknown session is not an error.
        hub.publish("nobody", &blocked_notification(&blocked_data()));
        assert!(rx.try_recv().is_err());

        drop(sink);
        assert!(!hub.is_connected("client"));
        assert!(hub.followed("client").is_empty());
    }

    #[tokio::test]
    async fn a_minimum_level_filters_what_a_stream_receives() {
        let hub = Arc::new(Hub::new());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let _sink = hub.connect("client", tx);
        hub.publish("client", &blocked_notification(&blocked_data()));
        assert!(rx.try_recv().is_ok());

        hub.set_level("client", "error");
        hub.publish("client", &blocked_notification(&blocked_data()));
        assert!(rx.try_recv().is_err());
        hub.publish("client", &failure_notification("s1", 7, MAX_FAILURES));
        assert!(rx.try_recv().is_ok());
    }

    #[tokio::test]
    async fn subscriptions_are_per_session_idempotent_and_bounded() {
        let hub = Arc::new(Hub::new());
        let (tx, _rx) = mpsc::unbounded_channel();
        let _sink = hub.connect("client", tx);
        assert!(hub.subscribe(&config(), "client", "s1").unwrap());
        assert!(!hub.subscribe(&config(), "client", "s1").unwrap());
        assert_eq!(hub.followed("client"), vec!["s1".to_owned()]);

        hub.unsubscribe("client", "s1").unwrap();
        assert!(hub.followed("client").is_empty());
        let error = hub.unsubscribe("client", "s1").unwrap_err();
        assert!(error.contains("does not follow"), "{error}");

        for index in 0..MAX_SUBSCRIPTIONS {
            hub.subscribe(&config(), "client", &format!("s{index}"))
                .unwrap();
        }
        let error = hub
            .subscribe(&config(), "client", "overflow")
            .expect_err("the cap refuses one more");
        assert!(error.contains("resources/unsubscribe"), "{error}");
    }

    #[tokio::test]
    async fn dropping_a_client_stops_its_watchers() {
        let hub = Arc::new(Hub::new());
        let (tx, _rx) = mpsc::unbounded_channel();
        let _sink = hub.connect("client", tx);
        hub.subscribe(&config(), "client", "s1").unwrap();
        assert_eq!(hub.followed("client"), vec!["s1".to_owned()]);
        hub.drop_client("client");
        assert!(hub.followed("client").is_empty());
        assert!(!hub.is_connected("client"));
    }
}
