//! `agy acp` processes kept running between turns, keyed by the session they
//! work for, as Claude Code's are. A process left alone too long is ended; the
//! provider then starts a new one and loads the conversation when it can.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use loom_harness::acp::{AcpClient, AcpEvent, AcpNext};
use loom_model::ModelMessage;

use crate::claude_code::live::Anchor;

/// How long an idle process is kept before eviction.
const IDLE_LIMIT: Duration = Duration::from_secs(10 * 60);
/// How long a process that waits for an approval is kept.
const PENDING_LIMIT: Duration = Duration::from_secs(4 * 60 * 60);
/// Default cap on warm subprocesses kept at once; each `agy acp` process holds
/// ~300–400 MiB RSS, so keeping the cap small prevents idle sessions from
/// exhausting host RAM. Override via `LOOM_MAX_KEPT_HARNESS_PROCESSES`.
const DEFAULT_MAX_KEPT: usize = 4;

fn max_kept() -> usize {
    crate::max_kept_harness_processes(DEFAULT_MAX_KEPT)
}

/// A permission request `agy` is still waiting to have answered.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Pending {
    pub request_id: serde_json::Value,
    pub tool: String,
    pub input: serde_json::Value,
    /// The option that allows the call once, when `agy` offered one.
    pub allow: Option<String>,
    /// The option that refuses the call, when `agy` offered one.
    pub reject: Option<String>,
}

/// One running `agy acp` and what it has seen.
pub(super) struct Live {
    pub client: AcpClient,
    /// What the process was started with; a change needs a new process.
    pub launch: String,
    /// `agy`'s id for the conversation the process holds.
    pub session_id: String,
    /// The model currently selected on the live `agy` session, so a model
    /// switch can call `session/set_model` in place without restarting `agy`.
    pub current_model: Option<String>,
    /// The ACP config option id for model selection, when advertised.
    pub model_config_option_id: Option<String>,
    /// Where the process stands in the transcript.
    pub anchor: Anchor,
    pub pending: Option<Pending>,
    /// User messages that arrived while a call waited and still need sending
    /// once `agy` finishes its turn.
    pub queued: Vec<String>,
    used: Instant,
}

impl Live {
    pub fn new(
        client: AcpClient,
        launch: String,
        session_id: String,
        current_model: Option<String>,
        model_config_option_id: Option<String>,
    ) -> Self {
        Self {
            client,
            launch,
            session_id,
            current_model,
            model_config_option_id,
            anchor: Anchor::default(),
            pending: None,
            queued: Vec::new(),
            used: Instant::now(),
        }
    }

    /// How many messages of `messages` this process has read, when it can
    /// serve that transcript.
    pub fn fits(&self, launch: &str, messages: &[ModelMessage]) -> Option<usize> {
        if self.launch != launch {
            return None;
        }
        self.anchor.locate(messages)
    }

    /// Drains what `agy` said between turns so stale updates do not leak into
    /// the next turn, returning them so any open permission request asked
    /// between turns can still be answered instead of deadlocking the process.
    pub fn drain(&mut self) -> Vec<AcpEvent> {
        let mut drained = Vec::new();
        while let AcpNext::Event(event) = self.client.try_next_event() {
            drained.push(*event);
        }
        if !drained.is_empty() {
            log::debug!(
                "[antigravity] agy said {} things between turns",
                drained.len()
            );
        }
        drained
    }

    fn expired(&self, now: Instant) -> bool {
        let limit = if self.pending.is_some() {
            PENDING_LIMIT
        } else {
            IDLE_LIMIT
        };
        now.duration_since(self.used) > limit
    }
}

fn locked() -> std::sync::MutexGuard<'static, HashMap<PathBuf, Live>> {
    static POOL: OnceLock<Mutex<HashMap<PathBuf, Live>>> = OnceLock::new();
    POOL.get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// Takes the process kept for `key`, if one is still running.
pub(super) fn take(key: &PathBuf) -> Option<Live> {
    let mut kept = locked().remove(key)?;
    if kept.client.has_exited() {
        log::info!("[antigravity] the kept process had exited; starting a new one");
        return None;
    }
    Some(kept)
}

/// Keeps `kept` for `key`, ending processes that waited too long.
pub(super) fn put(key: PathBuf, mut kept: Live) {
    if kept.client.has_exited() {
        return;
    }
    let now = Instant::now();
    kept.used = now;
    // Dropping a process ends it, so the ended ones are dropped after the lock
    // is released.
    let mut ended = Vec::new();
    {
        let mut pool = locked();
        let expired = pool
            .iter()
            .filter(|(_, other)| other.expired(now))
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        ended.extend(expired.iter().filter_map(|key| pool.remove(key)));
        ended.extend(pool.insert(key, kept));
        while pool.len() > max_kept() {
            let Some(oldest) = pool
                .iter()
                .min_by_key(|(_, other)| other.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            ended.extend(pool.remove(&oldest));
        }
    }
    drop(ended);
}

/// Evicts exited, expired, or non-pending idle Antigravity subprocesses that
/// have been unused for at least `min_idle`. Passing `Duration::ZERO` reclaims
/// every non-pending idle subprocess (used under host memory pressure).
pub fn evict_idle(min_idle: Duration) -> usize {
    let now = Instant::now();
    let ended: Vec<Live> = {
        let mut pool = locked();
        let keys = pool
            .iter_mut()
            .filter_map(|(key, other)| {
                (other.client.has_exited()
                    || other.expired(now)
                    || (other.pending.is_none() && now.duration_since(other.used) >= min_idle))
                    .then(|| key.clone())
            })
            .collect::<Vec<_>>();
        keys.into_iter()
            .filter_map(|key| pool.remove(&key))
            .collect()
    };
    let count = ended.len();
    drop(ended);
    count
}

/// Evicts any kept Antigravity subprocess whose pool key belongs to `session_id`
/// (matching the session id path component in either the build-cache key or the
/// session filesystem root).
pub fn evict_for_session(session_id: loom_core::AgentSessionId) -> usize {
    let needle = session_id.to_string();
    let ended: Vec<Live> = {
        let mut pool = locked();
        let keys = pool
            .keys()
            .filter(|key| crate::path_matches_session_id(key, &needle))
            .cloned()
            .collect::<Vec<_>>();
        keys.into_iter()
            .filter_map(|key| pool.remove(&key))
            .collect()
    };
    let count = ended.len();
    drop(ended);
    count
}

/// Drops and terminates every kept Antigravity ACP subprocess on worker shutdown.
pub fn shutdown_all() {
    let drained: Vec<Live> = locked().drain().map(|(_, live)| live).collect();
    drop(drained);
}
