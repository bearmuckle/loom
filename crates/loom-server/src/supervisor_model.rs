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
    let available_models: Vec<String> = providers
        .list_models()
        .map_err(|error| format!("could not list live models: {error}"))?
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
        .collect();
    if available_models.is_empty() {
        return Err("no live chat models are available".to_owned());
    }

    let candidates = resolve_supervisor_model_candidates(policy, &available_models);
    if candidates.is_empty() {
        return Err("no live chat models matched supervisor preferences".to_owned());
    }

    let deadline = Instant::now() + timeout;
    let mut failures = Vec::new();
    for (idx, (chosen_model_id, thinking)) in candidates.into_iter().enumerate() {
        let remaining = if idx == 0 {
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
        match attempt_supervisor_model_call(
            providers,
            &chosen_model_id,
            thinking,
            prompt,
            remaining,
        ) {
            Ok(reply) => return Ok(reply),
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
) -> std::result::Result<SupervisorModelReply, String> {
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
                Ok(SupervisorModelReply {
                    model_id: chosen_model_id.to_owned(),
                    text: trimmed.to_owned(),
                })
            }
        }
        Ok(Err(error)) => Err(format!("model {chosen_model_id} failed: {error}")),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            cancel.cancel();
            Err(format!(
                "model {chosen_model_id} timed out after {}s",
                timeout.as_secs()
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
