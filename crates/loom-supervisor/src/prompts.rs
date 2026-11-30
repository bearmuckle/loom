//! Pure prompt construction and model-resolution helpers for supervisor modes.
//!
//! All functions here are IO-free and enforce the supervisor rules floor in
//! system instructions. Model output can never authorize tool approvals beyond
//! the deterministic allowlists in [`crate::decide`] and
//! [`crate::rules_floor_allows_approval`].

use std::collections::BTreeSet;

use loom_core::ThinkingLevel;

use crate::policy::{
    DEFAULT_MODEL_PREFERENCE_KIND, SupervisorPolicy, format_preference_model_id,
    normalize_preference_model_id,
};

/// Free-text `model_preferences` kind reserved for supervisor model calls
/// (bot-mode conversation, AFK question drafting, and lead prompts).
pub const SUPERVISOR_MODEL_PREFERENCE_KIND: &str = "supervisor";

/// Non-negotiable rules floor injected into every supervisor model prompt.
pub const SUPERVISOR_RULES_FLOOR_PROMPT: &str = "Safety rules floor (non-negotiable): you can \
    never approve tool calls, widen allowlists, bypass approval policies, merge branches, or \
    archive sessions without explicit user confirmation. Tool approvals come strictly from the \
    deterministic allowlist rules engine.";

/// Rendered system and user messages for a supervisor model call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SupervisorPrompt {
    pub system: String,
    pub user: String,
}

/// Call-site kind fed into [`build_supervisor_prompt`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SupervisorPromptKind<'a> {
    /// Interactive human-to-supervisor conversation in bot mode.
    BotMode {
        user_message: &'a str,
        context_summary: &'a str,
    },
    /// Drafting an AFK reply to a pending agent question.
    AfkAnswer {
        question: &'a str,
        session_name: Option<&'a str>,
    },
    /// Engineering-lead coordination prompt (helper for future lead loop).
    Lead {
        goal: &'a str,
        status_summary: &'a str,
    },
}

/// Builds a prompt combining the effective policy's `instructions`, the
/// non-negotiable rules floor, and the call-site context.
pub fn build_supervisor_prompt(
    policy: &SupervisorPolicy,
    kind: SupervisorPromptKind<'_>,
) -> SupervisorPrompt {
    let instructions = policy.instructions.trim();
    let behavior_section = if instructions.is_empty() {
        "Supervisor instructions:\nFollow conservative supervision defaults: keep changes minimal \
         and reversible, surface blockers clearly, and never take destructive actions."
            .to_owned()
    } else {
        format!("Supervisor instructions:\n{instructions}")
    };

    let policy_summary = format!(
        "Effective policy summary: afk.enabled={}, afk.read_only_auto_approve={}, \
         afk.question_strategy={:?}, hung_watch.enabled={}, usage_guard.enabled={}",
        policy.afk.enabled,
        policy.afk.read_only_auto_approve,
        policy.afk.question_strategy,
        policy.hung_watch.enabled,
        policy.usage_guard.enabled,
    );

    let (role_guidance, user) = match kind {
        SupervisorPromptKind::BotMode {
            user_message,
            context_summary,
        } => {
            let role = "Mode: Bot-mode conversation with the operator. Answer concisely based on \
                        observed supervisor status, proposals, and decisions. Do not claim to have \
                        approved tools, merged code, or archived sessions from this chat.";
            let user = if context_summary.trim().is_empty() {
                user_message.trim().to_owned()
            } else {
                format!(
                    "Current supervisor context:\n{}\n\nOperator message:\n{}",
                    context_summary.trim(),
                    user_message.trim()
                )
            };
            (role, user)
        }
        SupervisorPromptKind::AfkAnswer {
            question,
            session_name,
        } => {
            let role = "Mode: AFK question answering. Recommend one concrete, reversible, \
                        conservative option with a short rationale so the agent can proceed safely \
                        while the operator is away. Do not tell the agent to bypass approvals or \
                        run forbidden tools.";
            let user = match session_name.map(str::trim).filter(|name| !name.is_empty()) {
                Some(name) => format!(
                    "Session: {name}\nPending agent question:\n{}",
                    question.trim()
                ),
                None => format!("Pending agent question:\n{}", question.trim()),
            };
            (role, user)
        }
        SupervisorPromptKind::Lead {
            goal,
            status_summary,
        } => {
            let role = "Mode: Engineering lead coordination. Break work into small slices, track \
                        dependencies and blockers, propose reviews or archives for human \
                        confirmation, and keep the operator informed.";
            let user = if status_summary.trim().is_empty() {
                format!("Goal:\n{}", goal.trim())
            } else {
                format!(
                    "Goal:\n{}\n\nStatus summary:\n{}",
                    goal.trim(),
                    status_summary.trim()
                )
            };
            (role, user)
        }
    };

    let system = format!(
        "You are Loom's built-in supervisor.\n\n{SUPERVISOR_RULES_FLOOR_PROMPT}\n\n\
         {role_guidance}\n\n{behavior_section}\n\n{policy_summary}"
    );
    SupervisorPrompt { system, user }
}

/// Resolves the ordered list of live candidate models (and optional thinking
/// levels) the supervisor driver or bot-mode chat should try from
/// `policy.model_preferences`.
///
/// Precedence:
/// 1. `model_preferences["supervisor"]` (preferred model, then fallbacks)
/// 2. `model_preferences["default"]` (preferred model, then fallbacks),
///    skipping models already included from `"supervisor"`
/// 3. If neither `"supervisor"` nor `"default"` matched any model in
///    `available_models`, the first model in `available_models` (with
///    `thinking: None`)
pub fn resolve_supervisor_model_candidates(
    policy: &SupervisorPolicy,
    available_models: &[String],
) -> Vec<(String, Option<ThinkingLevel>)> {
    if available_models.is_empty() {
        return Vec::new();
    }
    let normalized_available: Vec<String> = available_models
        .iter()
        .map(|raw| normalize_preference_model_id(raw).unwrap_or_else(|_| raw.trim().to_owned()))
        .collect();
    let available_set: BTreeSet<&str> = normalized_available.iter().map(String::as_str).collect();

    let mut candidates = Vec::new();
    let mut seen = BTreeSet::new();

    for kind in [SUPERVISOR_MODEL_PREFERENCE_KIND, "default"] {
        if let Some(pref) = policy.model_preferences.get(kind)
            && let Ok(normalized_pref) = pref.normalized()
        {
            for candidate in normalized_pref.candidate_models() {
                if available_set.contains(candidate) && seen.insert(candidate.to_owned()) {
                    candidates.push((candidate.to_owned(), normalized_pref.thinking));
                }
            }
        }
    }

    if !candidates.is_empty() {
        return candidates;
    }

    normalized_available
        .into_iter()
        .next()
        .map(|model| (model, None))
        .into_iter()
        .collect()
}

/// Resolves which live model (and optional thinking level) the supervisor driver
/// or bot-mode chat should try first from `policy.model_preferences`.
///
/// Precedence:
/// 1. `model_preferences["supervisor"]` (preferred model, then fallbacks)
/// 2. `model_preferences["default"]` (preferred model, then fallbacks)
/// 3. First model in `available_models` (with `thinking: None`)
pub fn resolve_supervisor_model(
    policy: &SupervisorPolicy,
    available_models: &[String],
) -> Option<(String, Option<ThinkingLevel>)> {
    resolve_supervisor_model_candidates(policy, available_models)
        .into_iter()
        .next()
}

/// Returns `true` when `raw_model_id` refers to a live supervisor-eligible
/// model (excluding built-in deterministic test providers and deciders).
pub fn is_live_supervisor_model_id(raw_model_id: &str) -> bool {
    let display = format_preference_model_id(raw_model_id);
    !display.is_empty()
        && display != "deterministic/demo"
        && !display.starts_with("deterministic/")
        && !display.starts_with("decider/")
}

/// Returns `true` when AFK `QuestionStrategy::Simplest` should attempt
/// model-assisted answer drafting (falling back deterministically to rules
/// when no live model succeeds), rather than staying strictly rules-only.
///
/// Shared by the Settings UI label (`Simplest (model, rules floor)` vs
/// `Simplest (rules-only)`) and the server supervisor driver so UI and
/// runtime agree on when the model path applies.
pub fn simplest_uses_model_path<'a>(
    policy: &SupervisorPolicy,
    available_models: impl IntoIterator<Item = &'a str>,
) -> bool {
    !policy.instructions.trim().is_empty()
        || policy
            .model_preferences
            .contains_key(SUPERVISOR_MODEL_PREFERENCE_KIND)
        || policy
            .model_preferences
            .contains_key(DEFAULT_MODEL_PREFERENCE_KIND)
        || available_models
            .into_iter()
            .any(is_live_supervisor_model_id)
}
