//! Server-side model helper for supervisor AFK question drafting and
//! bot-mode supervisor conversation.
//!
//! Safety invariant: model replies are text-only (`tools: []`), ignore any tool
//! calls emitted by a provider, and never approve tool calls or widen
//! allowlists. Any model error or timeout returns `Err(reason)` so callers fall
//! back deterministically to the rules-only behavior.

use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use loom_model::{
    CancellationToken, CompletionOptions, DECIDER_PROVIDER_ID, MessageRole, ModelId, ModelMessage,
    ModelRequest, ModelStreamEvent, StreamFlow,
};
use loom_protocol::{
    SupervisorOverview, SupervisorPolicy, SupervisorPrompt, SupervisorScope, ThinkingLevel,
    resolve_supervisor_model_candidates,
};
use loom_providers::ProviderRegistry;

use crate::backend::ResolvedSupervisorPolicy;

/// Provider ID for the built-in deterministic demo/test provider, excluded from
/// supervisor model resolution so supervisor chat and AFK drafting never return
/// canned demo responses.
const DETERMINISTIC_PROVIDER_ID: &str = "deterministic";
const DETERMINISTIC_DEMO_MODEL_ID: &str = "deterministic/demo";

/// Default timeout for supervisor model calls (AFK answers and bot-mode chat).
pub(crate) const DEFAULT_SUPERVISOR_MODEL_TIMEOUT: Duration = Duration::from_secs(30);

/// Successful text reply returned by [`complete_supervisor_prompt`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SupervisorModelReply {
    pub model_id: String,
    pub text: String,
    /// `true` when a fallback candidate answered after the primary candidate
    /// failed or timed out.
    pub used_fallback: bool,
    /// Summary of earlier candidate failures when `used_fallback` is `true`.
    pub fallback_reason: Option<String>,
}

/// Computes a per-candidate attempt timeout within `remaining_budget` so a hung
/// or slow candidate cannot starve later untried fallbacks.
///
/// Whenever later untried candidates exist (`remaining_candidates > 1`),
/// returns a share strictly smaller than `remaining_budget` (for any non-trivial
/// budget) so at least one fallback attempt can run within the overall timeout.
/// The last remaining candidate receives the full remaining budget.
pub(crate) fn per_attempt_timeout(
    remaining_budget: Duration,
    remaining_candidates: usize,
) -> Duration {
    if remaining_candidates <= 1 || remaining_budget.is_zero() {
        return remaining_budget;
    }
    let divisor = u32::try_from(remaining_candidates).unwrap_or(u32::MAX);
    let share = remaining_budget / divisor;
    if share.is_zero() {
        remaining_budget
    } else {
        share
    }
}

fn format_timeout_duration(timeout: Duration) -> String {
    if timeout >= Duration::from_secs(1) && timeout.subsec_millis() == 0 {
        format!("{}s", timeout.as_secs())
    } else {
        format!("{}ms", timeout.as_millis().max(1))
    }
}

/// Lists live supervisor-eligible model IDs from `providers` (excluding
/// built-in deterministic test providers and deciders).
pub(crate) fn live_supervisor_model_ids(
    providers: &ProviderRegistry,
) -> std::result::Result<Vec<String>, String> {
    providers
        .list_models()
        .map_err(|error| format!("could not list live models: {error}"))
        .map(|models| {
            models
                .into_iter()
                .filter(|descriptor| {
                    descriptor.provider.as_str() != DETERMINISTIC_PROVIDER_ID
                        && descriptor.id.as_str() != DETERMINISTIC_DEMO_MODEL_ID
                        && descriptor.provider.as_str() != DECIDER_PROVIDER_ID
                })
                .map(|descriptor| {
                    ModelId::for_provider(&descriptor.provider, &descriptor.id)
                        .as_str()
                        .to_owned()
                })
                .collect()
        })
}

/// Runs a non-tool model completion for `prompt`, trying candidate models from
/// `policy`'s `supervisor` -> `default` (primary + configured fallbacks) or the
/// first available live model (excluding deterministic test providers and
/// deciders) until one succeeds or all candidates fail.
pub(crate) fn complete_supervisor_prompt(
    providers: &ProviderRegistry,
    policy: &SupervisorPolicy,
    prompt: &SupervisorPrompt,
    timeout: Duration,
) -> std::result::Result<SupervisorModelReply, String> {
    let available_models = live_supervisor_model_ids(providers)?;
    if available_models.is_empty() {
        return Err("no live chat models are available".to_owned());
    }

    let candidates = resolve_supervisor_model_candidates(policy, &available_models);
    if candidates.is_empty() {
        return Err("no live chat models matched supervisor preferences".to_owned());
    }

    let total_candidates = candidates.len();
    let deadline = Instant::now() + timeout;
    let mut failures = Vec::new();
    for (idx, (chosen_model_id, thinking)) in candidates.into_iter().enumerate() {
        let remaining_candidates = total_candidates - idx;
        let remaining_budget = if idx == 0 {
            timeout
        } else {
            let Some(left) = deadline
                .checked_duration_since(Instant::now())
                .filter(|duration| !duration.is_zero())
            else {
                failures.push(format!(
                    "skipped fallback {chosen_model_id}: timeout budget exhausted"
                ));
                break;
            };
            left
        };
        let attempt_timeout = per_attempt_timeout(remaining_budget, remaining_candidates);
        match attempt_supervisor_model_call(
            providers,
            &chosen_model_id,
            thinking,
            prompt,
            attempt_timeout,
        ) {
            Ok((model_id, text)) => {
                let used_fallback = idx > 0;
                let fallback_reason = used_fallback.then(|| failures.join("; "));
                return Ok(SupervisorModelReply {
                    model_id,
                    text,
                    used_fallback,
                    fallback_reason,
                });
            }
            Err(error) => failures.push(error),
        }
    }

    Err(failures.join("; "))
}

fn attempt_supervisor_model_call(
    providers: &ProviderRegistry,
    chosen_model_id: &str,
    thinking: Option<ThinkingLevel>,
    prompt: &SupervisorPrompt,
    timeout: Duration,
) -> std::result::Result<(String, String), String> {
    let model_id = ModelId::new(chosen_model_id.to_owned());
    let mut provider = providers
        .provider(&model_id)
        .map_err(|error| format!("model {chosen_model_id} unavailable: {error}"))?;

    let request = ModelRequest {
        model: provider.descriptor().id.clone(),
        messages: vec![
            ModelMessage::new(MessageRole::System, prompt.system.clone()),
            ModelMessage::new(MessageRole::User, prompt.user.clone()),
        ],
        tools: Vec::new(),
        options: CompletionOptions {
            temperature: Some(0.2),
            max_output_tokens: Some(512),
            stop_sequences: Vec::new(),
            thinking,
        },
    };

    let cancel = CancellationToken::new();
    let cancel_for_worker = cancel.clone();
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("loom-supervisor-model".to_owned())
        .spawn(move || {
            let mut text = String::new();
            let result = provider.stream(&request, &cancel_for_worker, &mut |event| {
                match event {
                    ModelStreamEvent::TextDelta { text: delta } => text.push_str(&delta),
                    // Fail-closed: supervisor chat/AFK drafting never executes or
                    // forwards model-suggested tool calls.
                    ModelStreamEvent::ToolCallDelta { .. }
                    | ModelStreamEvent::InvalidToolCall { .. }
                    | ModelStreamEvent::ReasoningDelta { .. }
                    | ModelStreamEvent::Usage { .. }
                    | ModelStreamEvent::Limits { .. }
                    | ModelStreamEvent::Completed { .. } => {}
                }
                Ok(StreamFlow::Continue)
            });
            let _ = tx.send(result.map(|()| text));
        })
        .map_err(|error| format!("could not spawn supervisor model thread: {error}"))?;

    match rx.recv_timeout(timeout) {
        Ok(Ok(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Err(format!("model {chosen_model_id} returned an empty reply"))
            } else {
                Ok((chosen_model_id.to_owned(), trimmed.to_owned()))
            }
        }
        Ok(Err(error)) => Err(format!("model {chosen_model_id} failed: {error}")),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            cancel.cancel();
            Err(format!(
                "model {chosen_model_id} timed out after {}",
                format_timeout_duration(timeout)
            ))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(format!("model {chosen_model_id} worker disconnected"))
        }
    }
}

/// Deterministic rules-only summary returned by `SupervisorRequest::Chat` when
/// no model is available or the model call fails.
pub(crate) fn format_rules_only_chat_reply(
    scope: SupervisorScope,
    resolved: &ResolvedSupervisorPolicy,
    overview: &SupervisorOverview,
    fallback_reason: &str,
) -> String {
    let preset_note = match (
        resolved.applied_preset_name.as_deref(),
        resolved.applied_preset_version,
    ) {
        (Some(name), Some(version)) => format!("Preset: {name} (v{version}). "),
        _ => String::new(),
    };
    let mode_note = if !resolved.stored {
        "Supervisor is dormant (no saved policy).".to_owned()
    } else {
        format!(
            "Policy v{} active ({preset_note}AFK={}, read_only_auto_approve={}, hung_watch={}, \
             usage_guard={}).",
            resolved.version,
            resolved.policy.afk.enabled,
            resolved.policy.afk.read_only_auto_approve,
            resolved.policy.hung_watch.enabled,
            resolved.policy.usage_guard.enabled
        )
    };
    format!(
        "Rules-only status for {scope} ({fallback_reason}): {mode_note} Journal summary: {} \
         approved, {} rejected, {} answered, {} hung notices, {} usage warnings, {} open \
         proposals. Tool approvals remain governed strictly by the allowlist rules floor.",
        overview.approved_count,
        overview.rejected_count,
        overview.answered_count,
        overview.hung_notices_count,
        overview.usage_warnings_count,
        overview.open_proposals_count,
    )
}
