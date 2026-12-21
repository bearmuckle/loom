mod activity;
mod agent;
mod config;
mod decision;
mod events;
mod provider;
mod tool;

pub use activity::{
    AgentActivityData, AgentActivityKind, AgentActivityRecord, AgentActivityStatus,
    FileActivityOperation,
};
pub use agent::{
    AGENT_RUN_FAILURE_SUMMARY_PREFIX, AGENT_RUN_LIMIT_FAILURE_REASON, AgentEvent,
    AgentExecutionStateRecord, AgentInteractionKind, AgentInteractionRecord,
    AgentInteractionStatus, AgentPlan, AgentPlanStep, AgentRunAttemptRecord, AgentRunSnapshot,
    AgentRunState, AgentToolAttemptRecord, AgentToolAttemptState, AgentToolCallRecord,
    ApprovalDecision, ProjectJoinContinuation,
};
pub use config::{
    ANTIGRAVITY_DEFAULT_MODEL, ANTIGRAVITY_PROVIDER_ID, CLAUDE_CODE_MODELS,
    CLAUDE_CODE_PERMISSION_APPROVED, CLAUDE_CODE_PERMISSION_TOOL, CLAUDE_CODE_PROVIDER_ID,
    CredentialRef, CredentialReference, DECIDER_DISPLAY_NAME, DECIDER_PROVIDER_ID,
    DEEPSEEK_API_ENDPOINT, DEEPSEEK_CONTEXT_WINDOW, DEEPSEEK_DEFAULT_MODEL,
    DEEPSEEK_MAX_OUTPUT_TOKENS, DEEPSEEK_PROVIDER_ID, DeciderSource, GITHUB_COPILOT_API_ENDPOINT,
    GITHUB_COPILOT_CREDENTIAL_REF, GITHUB_COPILOT_DEFAULT_MODEL, GITHUB_COPILOT_PROVIDER_ID,
    GITHUB_REPOSITORY_CREDENTIAL_REF, OPENAI_API_ENDPOINT, OPENAI_COMPATIBLE_CREDENTIAL_REF,
    OPENAI_COMPATIBLE_PROVIDER_ID, OPENAI_DEFAULT_MODEL, OPENAI_PROVIDER_ID,
    OPENCODE_DECIDER_ENDPOINT, OPENCODE_DECIDER_MODEL, ProviderConfig, ProviderUsageKey,
    TYPESAFE_DECIDER_ENDPOINT, TYPESAFE_DECIDER_MODEL, UsageLedger, antigravity_descriptor,
    declared_context_window, deterministic_descriptor, github_copilot_descriptor,
};
pub use decision::{
    DECIDE_TOOL_NAME, DecisionAnswer, DecisionCallUsage, DecisionDescriptor, DecisionOption,
    DecisionProvider, DecisionQuestion, DecisionRequest, DecisionResponse, MAX_DECISION_OPTIONS,
    MAX_DECISION_QUESTION_ID_BYTES, MAX_DECISION_QUESTIONS, MAX_DECISION_STATE_BYTES,
    MIN_DECISION_OPTIONS, decision_result_for_model, decision_result_usage,
};
pub use events::{
    MAX_AGENT_RUN_MESSAGE_CONTENT_RANGE_BYTES, MAX_AGENT_RUN_MESSAGE_PAGE_SIZE,
    MAX_AGENT_RUN_TRANSCRIPT_MESSAGE_BYTES, MAX_AGENT_RUN_TRANSCRIPT_PAGE_SIZE,
    MAX_MERGED_DELTA_TEXT_BYTES, ServerEvent, ServerEventEnvelope, WorkspaceEvent,
    WorkspaceEventEnvelope, WorkspaceFeedEvent, merge_adjacent_deltas,
};
pub use provider::{
    CancellationToken, CollectingSink, ModelProvider, ModelStreamSink, ProviderDescriptor,
    ProviderHealth, ProviderHealthState, ProviderKind, ProviderSummary, ProviderUsageRecord,
    ProviderUsageSummary, StreamFlow, UnavailableProvider, cancelled_error,
    estimate_message_tokens, estimate_tokens,
};
pub use tool::{ToolResult, ToolResultKind, tool_result_kind};

use loom_core::ToolCallId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct ProviderId(String);

impl ProviderId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for ProviderId {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for ProviderId {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct ModelId(String);

impl ModelId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Select a raw model from one exact provider using a reserved, versioned
    /// encoding that is reversible even when identifiers contain delimiters.
    /// Provider configuration and wire payloads must keep the raw model ID.
    pub fn for_provider(provider: &ProviderId, model: &ModelId) -> Self {
        let pair =
            serde_json::to_string(&(provider, model)).expect("string identifiers always serialize");
        Self::new(format!("loom:model:v1:{pair}"))
    }

    /// Decode an explicit provider selection. Ordinary raw IDs are not split
    /// by separators; malformed or unknown-version selectors return `None`.
    pub fn provider_model(&self) -> Option<(ProviderId, ModelId)> {
        serde_json::from_str(self.as_str().strip_prefix("loom:model:v1:")?).ok()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for ModelId {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for ModelId {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ModelCapabilities {
    pub streaming: bool,
    pub tool_calling: bool,
    pub vision: bool,
    pub json_mode: bool,
}

impl ModelCapabilities {
    pub fn intersect(self, other: Self) -> Self {
        Self {
            streaming: self.streaming && other.streaming,
            tool_calling: self.tool_calling && other.tool_calling,
            vision: self.vision && other.vision,
            json_mode: self.json_mode && other.json_mode,
        }
    }

    pub fn intersection(&self, other: &Self) -> Self {
        self.clone().intersect(other.clone())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ModelDescriptor {
    pub id: ModelId,
    pub provider: ProviderId,
    pub display_name: String,
    pub context_window: Option<u32>,
    /// Maximum prompt size advertised by the provider for this model.
    #[serde(default)]
    pub max_input_tokens: Option<u32>,
    /// Maximum completion size advertised by the provider for this model.
    #[serde(default)]
    pub max_output_tokens: Option<u32>,
    pub capabilities: ModelCapabilities,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ModelMessage {
    pub role: MessageRole,
    pub content: String,
    pub name: Option<String>,
    pub tool_call_id: Option<ToolCallId>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    /// Provider reasoning that must be echoed back on assistant turns
    /// (e.g. DeepSeek thinking mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    /// The conversation an agent harness (Claude Code, Antigravity) kept for
    /// this assistant turn, prefixed with the harness's provider id. A provider
    /// built after a worker restart continues that conversation instead of
    /// starting a new one from a recap. Never sent to a model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_session: Option<String>,
}

impl ModelMessage {
    pub fn new(role: MessageRole, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            name: None,
            tool_call_id: None,
            tool_calls: Vec::new(),
            reasoning_content: None,
            provider_session: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct CompletionOptions {
    pub temperature: Option<f32>,
    pub max_output_tokens: Option<u32>,
    pub stop_sequences: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ModelRequest {
    pub model: ModelId,
    pub messages: Vec<ModelMessage>,
    pub tools: Vec<ToolDefinition>,
    pub options: CompletionOptions,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ToolCall {
    pub id: ToolCallId,
    pub name: String,
    pub arguments: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    ToolCall,
    Length,
    Cancelled,
    Error,
    ErrorWithMessage { message: String },
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
}

/// One account usage-limit window a provider reports, such as a five-hour
/// plan window.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageLimitWindow {
    /// The provider's name for the window, such as `five_hour`.
    pub name: String,
    /// Percent of the window used, rounded, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<u32>,
    /// When the window resets, in Unix seconds, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<u64>,
    /// The provider's status for the window, such as `allowed` or `rejected`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

impl UsageLimitWindow {
    /// A readable name for the window, such as `5-hour` or `Weekly`.
    pub fn label(&self) -> String {
        match self.name.as_str() {
            "five_hour" => "5-hour".to_owned(),
            "seven_day" => "Weekly".to_owned(),
            "seven_day_opus" => "Weekly (Opus)".to_owned(),
            "seven_day_sonnet" => "Weekly (Sonnet)".to_owned(),
            "gemini_five_hour" => "Gemini · 5-hour".to_owned(),
            "gemini_seven_day" => "Gemini · Weekly".to_owned(),
            "claude_gpt_five_hour" => "Claude & GPT · 5-hour".to_owned(),
            "claude_gpt_seven_day" => "Claude & GPT · Weekly".to_owned(),
            other => other.replace('_', " "),
        }
    }
}

/// The account usage limits a provider last reported.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageLimits {
    /// The overall status, such as `allowed`, `allowed_warning`, or `rejected`.
    pub status: String,
    #[serde(default)]
    pub windows: Vec<UsageLimitWindow>,
    /// Whether usage now draws on paid overage.
    #[serde(default)]
    pub using_overage: bool,
    /// When the provider reported these limits, in Unix seconds, so a stored
    /// copy can say how old it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_at: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ModelStreamEvent {
    TextDelta {
        text: String,
    },
    /// Provider-reported reasoning/thinking summary. Optional and never
    /// required by the agent runtime; providers that do not expose it simply
    /// never emit this variant.
    ReasoningDelta {
        text: String,
    },
    ToolCallDelta {
        call: ToolCall,
    },
    /// Reports one tool call whose arguments could not be decoded, without
    /// failing the completion. The runtime answers that call with a tool error
    /// so the model can resend it while the remaining calls in the same
    /// completion are still processed.
    InvalidToolCall {
        name: String,
        reason: String,
    },
    Usage {
        usage: TokenUsage,
    },
    /// The account's usage limits. Optional; providers that do not report
    /// limits never emit this variant.
    Limits {
        limits: UsageLimits,
    },
    /// Provider-reported context window utilization (used vs total tokens),
    /// emitted by harnesses such as Antigravity that manage their own context.
    ContextUsage {
        used_tokens: u64,
        total_tokens: u64,
    },
    /// Provider-reported turn cost in microdollars ($1e-6), emitted when a
    /// harness reports direct billing cost instead of per-token pricing.
    ProviderCost {
        cost_micros: u64,
    },
    /// Provider-reported structured plan (for example ACP `plan` updates from
    /// Antigravity) surfaced in Loom's plan bar without requiring a tool call.
    Plan {
        plan: AgentPlan,
    },
    /// The conversation an agent harness kept for this turn; see
    /// [`ModelMessage::provider_session`]. Providers that keep no conversation
    /// of their own never emit this variant.
    ProviderSession {
        id: String,
    },
    Completed {
        reason: FinishReason,
    },
}

#[cfg(test)]
mod tests {
    use super::{
        CompletionOptions, FinishReason, MessageRole, ModelCapabilities, ModelId, ModelMessage,
        ModelStreamEvent, OPENAI_DEFAULT_MODEL, ProviderConfig, ProviderHealth, ProviderId,
        ProviderKind, ProviderSummary, TokenUsage, declared_context_window,
    };

    #[test]
    fn provider_model_selections_round_trip_arbitrary_identifiers() {
        for provider in ["openai", "a/b:c\"\\\n雪", ""] {
            for raw in ["gpt-4o", "org/model:tag", "loom:model:v1:[\"a\",\"b\"]", ""] {
                let provider = ProviderId::new(provider);
                let raw = ModelId::new(raw);
                let selector = ModelId::for_provider(&provider, &raw);
                assert_eq!(selector.provider_model(), Some((provider, raw)));
                let saved = serde_json::to_string(&selector).unwrap();
                assert_eq!(serde_json::from_str::<ModelId>(&saved).unwrap(), selector);
            }
        }
        for raw in [
            "gpt-4o",
            "org/model",
            "loom:model:v1:invalid",
            "loom:model:v1:[1,2]",
            "loom:model:v1:[\"a\"]",
            "loom:model:v2:[\"a\",\"b\"]",
        ] {
            assert_eq!(ModelId::new(raw).provider_model(), None);
        }
    }

    #[test]
    fn identifiers_and_messages_serialize_as_stable_values() {
        assert_eq!(ModelId::from("model-x").as_str(), "model-x");
        assert_eq!(
            ProviderId::from(String::from("provider-y")).as_str(),
            "provider-y"
        );
        let message = ModelMessage::new(MessageRole::User, "hello");
        assert_eq!(message.content, "hello");
        assert!(message.name.is_none());
        assert!(message.tool_calls.is_empty());
        assert_eq!(serde_json::to_value(&message).unwrap()["role"], "user");
        assert_eq!(
            serde_json::from_value::<MessageRole>(serde_json::json!("assistant")).unwrap(),
            MessageRole::Assistant
        );
        assert_eq!(
            serde_json::to_value(ModelStreamEvent::Completed {
                reason: FinishReason::ToolCall
            })
            .unwrap(),
            serde_json::json!({ "type": "completed", "data": { "reason": "tool_call" } })
        );
    }

    #[test]
    fn invalid_tool_calls_serialize_with_a_stable_type_tag() {
        assert_eq!(
            serde_json::to_value(ModelStreamEvent::InvalidToolCall {
                name: "read_file".to_owned(),
                reason: "arguments were not valid JSON".to_owned(),
            })
            .unwrap(),
            serde_json::json!({
                "type": "invalid_tool_call",
                "data": {
                    "name": "read_file",
                    "reason": "arguments were not valid JSON"
                }
            })
        );
    }

    #[test]
    fn model_descriptors_accept_persisted_records_without_advertised_limits() {
        let descriptor: super::ModelDescriptor = serde_json::from_value(serde_json::json!({
            "id": "fixture/model",
            "provider": "fixture",
            "display_name": "Fixture model",
            "context_window": 8192,
            "capabilities": {
                "streaming": false,
                "tool_calling": false,
                "vision": false,
                "json_mode": false
            }
        }))
        .unwrap();
        assert_eq!(descriptor.max_input_tokens, None);
        assert_eq!(descriptor.max_output_tokens, None);
    }

    #[test]
    fn model_capabilities_intersect_every_supported_feature() {
        let all = ModelCapabilities {
            streaming: true,
            tool_calling: true,
            vision: true,
            json_mode: true,
        };
        let partial = ModelCapabilities {
            streaming: true,
            tool_calling: false,
            vision: true,
            json_mode: false,
        };
        assert_eq!(all.clone().intersection(&partial), partial);
        assert_eq!(
            all.intersect(ModelCapabilities::default()),
            ModelCapabilities::default()
        );
        assert_eq!(
            serde_json::from_value::<CompletionOptions>(serde_json::json!({
                "stop_sequences": []
            }))
            .unwrap(),
            CompletionOptions {
                stop_sequences: Vec::new(),
                ..CompletionOptions::default()
            }
        );
        assert_eq!(TokenUsage::default().cached_input_tokens, 0);
    }

    #[test]
    fn declared_context_windows_cover_the_supported_openai_families() {
        for (model, window) in [
            ("gpt-4.1", 1_047_576),
            ("gpt-4.1-mini", 1_047_576),
            ("gpt-4.1-nano", 1_047_576),
            ("gpt-4o", 128_000),
            ("gpt-4o-mini", 128_000),
            ("gpt-5", 400_000),
            ("gpt-5-mini", 400_000),
            ("gpt-5-nano", 400_000),
            ("o3", 200_000),
            ("o3-mini", 200_000),
            ("o4-mini", 200_000),
            ("gpt-6-astra", 128_000),
            ("gpt-6-sol", 128_000),
            ("gpt-6-luna", 128_000),
        ] {
            assert_eq!(declared_context_window(model), Some(window), "{model}");
        }
        assert_eq!(
            declared_context_window("gpt-4.1-2025-04-14"),
            Some(1_047_576)
        );
        assert_eq!(declared_context_window("o3-mini-2025-01-31"), Some(200_000));
        for unknown in ["fixture-model", "gpt-6-audio", "text-embedding-3-small", ""] {
            assert_eq!(declared_context_window(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn openai_provider_config_records_the_declared_context_window() {
        let config = ProviderConfig::openai(OPENAI_DEFAULT_MODEL);
        assert_eq!(
            config.models[0].context_window,
            declared_context_window(OPENAI_DEFAULT_MODEL)
        );
        assert_eq!(config.models[0].context_window, Some(128_000));
        assert_eq!(
            ProviderConfig::openai("gpt-4.1").models[0].context_window,
            Some(1_047_576)
        );
        assert_eq!(
            ProviderConfig::openai("fixture-model").models[0].context_window,
            None
        );
    }

    #[test]
    fn only_official_api_providers_require_a_credential_to_be_usable() {
        let summary = |kind, credential_id| ProviderSummary {
            id: ProviderId::new("fixture"),
            kind,
            display_name: "Fixture".to_owned(),
            models: Vec::new(),
            credential_id,
            api_key_configurable: false,
            health: ProviderHealth::default(),
            usage_limits: None,
        };

        assert!(ProviderKind::DeepSeek.requires_credential());
        assert!(ProviderKind::OpenAi.requires_credential());
        assert!(!ProviderKind::OpenAiCompatible.requires_credential());
        assert!(!ProviderKind::Ollama.requires_credential());

        assert!(!summary(ProviderKind::DeepSeek, None).is_usable());
        assert!(summary(ProviderKind::DeepSeek, Some("key".to_owned())).is_usable());
        assert!(!summary(ProviderKind::OpenAi, None).is_usable());
        assert!(summary(ProviderKind::Ollama, None).is_usable());
    }
}
