use std::collections::BTreeMap;

use loom_core::UsageSnapshot;
use serde::{Deserialize, Serialize};

use crate::{
    ModelCapabilities, ModelDescriptor, ModelId, ProviderId, ProviderKind, ProviderUsageSummary,
    TokenUsage,
};

pub const GITHUB_COPILOT_PROVIDER_ID: &str = "github-copilot";
pub const GITHUB_COPILOT_CREDENTIAL_REF: &str = "github-copilot";
pub const GITHUB_REPOSITORY_CREDENTIAL_REF: &str = "github-repository";
pub const GITHUB_COPILOT_DEFAULT_MODEL: &str = "gpt-6-luna";
pub const OPENAI_PROVIDER_ID: &str = "openai";
pub const OPENAI_API_ENDPOINT: &str = "https://api.openai.com/v1/chat/completions";
pub const OPENAI_DEFAULT_MODEL: &str = "gpt-6-luna";
/// The provider id of an operator-supplied OpenAI-compatible gateway, which is
/// registered from the environment rather than from the Providers dialog.
pub const OPENAI_COMPATIBLE_PROVIDER_ID: &str = "openai-compatible";
/// The one credential-store reference a gateway registered from the environment
/// is stored under, so a provider summary carries a reference and never a key.
pub const OPENAI_COMPATIBLE_CREDENTIAL_REF: &str = "openai-compatible";
pub const DEEPSEEK_PROVIDER_ID: &str = "deepseek";
pub const DEEPSEEK_API_ENDPOINT: &str = "https://api.deepseek.com/chat/completions";
pub const DEEPSEEK_DEFAULT_MODEL: &str = "deepseek-flash";
/// DeepSeek's Chat Completions API caps `max_tokens` at 8,192. Advertise it so
/// context budgeting reserves usable output room instead of the conservative
/// unknown-model fallback, which is too small for thinking models.
pub const DEEPSEEK_MAX_OUTPUT_TOKENS: u32 = 8_192;
/// Context window of the official DeepSeek API models. The API's model list
/// publishes no window, so every official DeepSeek model gets this one.
pub const DEEPSEEK_CONTEXT_WINDOW: u32 = 1_000_000;
/// The provider id of the `claude` CLI a worker is told to drive.
pub const CLAUDE_CODE_PROVIDER_ID: &str = "claude-code";

/// The call a Claude Code turn ends with when the CLI wants a tool the person
/// has not approved. Approving it runs nothing: the next turn lets the CLI
/// retry the tool it names in `tool` with `input`.
pub const CLAUDE_CODE_PERMISSION_TOOL: &str = "claude_code_permission";
/// The output an approved permission call leaves in the transcript.
pub const CLAUDE_CODE_PERMISSION_APPROVED: &str = "approved";
/// The model aliases `claude --model` accepts, offered as Loom models. The
/// first one lets the CLI pick its own default.
pub const CLAUDE_CODE_MODELS: [(&str, &str); 4] = [
    ("default", "Claude Code (default model)"),
    ("sonnet", "Claude Code · Sonnet"),
    ("opus", "Claude Code · Opus"),
    ("fable", "Claude Code · Fable"),
];
/// The provider id of the Antigravity `agy` CLI a worker is told to drive.
pub const ANTIGRAVITY_PROVIDER_ID: &str = "antigravity";
/// The model id that leaves the choice of model to `agy`.
pub const ANTIGRAVITY_DEFAULT_MODEL: &str = "antigravity:default";
pub const GITHUB_COPILOT_API_ENDPOINT: &str = "https://api.githubcopilot.com";
/// The one provider entry a Jev decision model uses.
///
/// It is not a chat provider: the registry keeps its models out of the catalog,
/// so no run can select one, and it is usable only once its credential resolves.
/// Raw keys stay in the credential store; the entry holds a reference.
pub const DECIDER_PROVIDER_ID: &str = "decider";
pub const DECIDER_DISPLAY_NAME: &str = "Jev (decision model)";
/// OpenCode (Go/Zen) inference. It serves the pinned `jev-1.13` and the free
/// `jev-1.13-free`; the paid alias needs account credit.
pub const OPENCODE_DECIDER_ENDPOINT: &str = "https://opencode.ai/inference/systemone/v1/systemone";
pub const OPENCODE_DECIDER_MODEL: &str = "jev-1.13";
/// TypeSafe's own host. `jev-latest` is an alias the service resolves per
/// request, so an answer may name a version (`jev-1.14.0`) instead.
pub const TYPESAFE_DECIDER_ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";
pub const TYPESAFE_DECIDER_MODEL: &str = "jev-latest";

/// Where a Jev decision model is served from, and the model that host answers
/// under by default.
///
/// Both hosts accept the same request and answer shapes, so the source is only
/// an endpoint, a model and the key the operator supplies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeciderSource {
    OpenCode,
    TypeSafe,
}

impl DeciderSource {
    pub fn endpoint(self) -> &'static str {
        match self {
            DeciderSource::OpenCode => OPENCODE_DECIDER_ENDPOINT,
            DeciderSource::TypeSafe => TYPESAFE_DECIDER_ENDPOINT,
        }
    }

    /// The model this source answers under unless the operator picks another.
    pub fn model(self) -> &'static str {
        match self {
            DeciderSource::OpenCode => OPENCODE_DECIDER_MODEL,
            DeciderSource::TypeSafe => TYPESAFE_DECIDER_MODEL,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct CredentialRef(String);

pub type CredentialReference = CredentialRef;

impl CredentialRef {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for CredentialRef {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for CredentialRef {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProviderConfig {
    pub id: ProviderId,
    pub kind: ProviderKind,
    pub display_name: String,
    pub endpoint: Option<String>,
    pub models: Vec<ModelDescriptor>,
    pub credential: Option<CredentialRef>,
    pub input_cost_micros_per_1k: u64,
    pub output_cost_micros_per_1k: u64,
}

impl ProviderConfig {
    pub fn deterministic() -> Self {
        Self {
            id: ProviderId::new("deterministic"),
            kind: ProviderKind::Deterministic,
            display_name: "Deterministic test provider".to_owned(),
            endpoint: None,
            models: vec![deterministic_descriptor()],
            credential: None,
            input_cost_micros_per_1k: 0,
            output_cost_micros_per_1k: 0,
        }
    }

    pub fn openai_compatible(
        id: impl Into<ProviderId>,
        display_name: impl Into<String>,
        endpoint: impl Into<String>,
        model: ModelDescriptor,
        credential: Option<CredentialRef>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: ProviderKind::OpenAiCompatible,
            display_name: display_name.into(),
            endpoint: Some(endpoint.into()),
            models: vec![model],
            credential,
            input_cost_micros_per_1k: 0,
            output_cost_micros_per_1k: 0,
        }
    }

    /// Official OpenAI API, exposed separately from OpenAI-compatible gateways.
    pub fn openai(model: impl Into<ModelId>) -> Self {
        let id = ProviderId::new(OPENAI_PROVIDER_ID);
        let model = model.into();
        let context_window = declared_context_window(model.as_str());
        Self {
            id: id.clone(),
            kind: ProviderKind::OpenAi,
            display_name: "OpenAI".to_owned(),
            endpoint: Some(OPENAI_API_ENDPOINT.to_owned()),
            models: vec![ModelDescriptor {
                id: model,
                provider: id,
                display_name: "OpenAI model".to_owned(),
                context_window,
                max_input_tokens: None,
                max_output_tokens: None,
                capabilities: ModelCapabilities {
                    streaming: true,
                    tool_calling: true,
                    vision: true,
                    json_mode: true,
                },
            }],
            credential: None,
            input_cost_micros_per_1k: 0,
            output_cost_micros_per_1k: 0,
        }
    }

    /// Official DeepSeek API, exposed separately from OpenAI-compatible gateways.
    pub fn deepseek(model: impl Into<ModelId>) -> Self {
        let id = ProviderId::new(DEEPSEEK_PROVIDER_ID);
        Self {
            id: id.clone(),
            kind: ProviderKind::DeepSeek,
            display_name: "DeepSeek".to_owned(),
            endpoint: Some(DEEPSEEK_API_ENDPOINT.to_owned()),
            models: vec![ModelDescriptor {
                id: model.into(),
                provider: id,
                display_name: "DeepSeek model".to_owned(),
                context_window: Some(DEEPSEEK_CONTEXT_WINDOW),
                max_input_tokens: None,
                max_output_tokens: Some(DEEPSEEK_MAX_OUTPUT_TOKENS),
                capabilities: ModelCapabilities {
                    streaming: true,
                    tool_calling: true,
                    vision: false,
                    json_mode: true,
                },
            }],
            credential: None,
            input_cost_micros_per_1k: 0,
            output_cost_micros_per_1k: 0,
        }
    }

    pub fn ollama(endpoint: impl Into<String>, model: impl Into<ModelId>) -> Self {
        let model = model.into();
        let model_descriptor = ModelDescriptor {
            id: model,
            provider: ProviderId::new("ollama"),
            display_name: "Ollama local model".to_owned(),
            context_window: Some(32_768),
            max_input_tokens: None,
            max_output_tokens: None,
            capabilities: ModelCapabilities {
                streaming: false,
                tool_calling: true,
                vision: false,
                json_mode: true,
            },
        };
        Self {
            id: ProviderId::new("ollama"),
            kind: ProviderKind::Ollama,
            display_name: "Ollama local runtime".to_owned(),
            endpoint: Some(endpoint.into()),
            models: vec![model_descriptor],
            credential: None,
            input_cost_micros_per_1k: 0,
            output_cost_micros_per_1k: 0,
        }
    }

    /// The `claude` CLI at `binary`, which runs its own tools in the session's
    /// working directory. It holds no credential here: the CLI uses the login
    /// of the account that runs the worker.
    pub fn claude_code(binary: impl Into<String>) -> Self {
        let id = ProviderId::new(CLAUDE_CODE_PROVIDER_ID);
        Self {
            id: id.clone(),
            kind: ProviderKind::ClaudeCode,
            display_name: "Claude Code".to_owned(),
            endpoint: Some(binary.into()),
            models: CLAUDE_CODE_MODELS
                .iter()
                .map(|(alias, name)| ModelDescriptor {
                    id: ModelId::new(format!("{CLAUDE_CODE_PROVIDER_ID}:{alias}")),
                    provider: id.clone(),
                    display_name: (*name).to_owned(),
                    context_window: Some(200_000),
                    max_input_tokens: None,
                    max_output_tokens: None,
                    // Claude Code runs its own tools, so Loom offers it none.
                    capabilities: ModelCapabilities {
                        streaming: true,
                        tool_calling: false,
                        vision: false,
                        json_mode: false,
                    },
                })
                .collect(),
            credential: None,
            input_cost_micros_per_1k: 0,
            output_cost_micros_per_1k: 0,
        }
    }

    /// The Antigravity `agy` CLI at `binary`, which runs its own tools in the
    /// session's working directory. Like Claude Code it holds no credential:
    /// `agy` uses the sign-in of the account that runs the worker. Until
    /// discovery asks `agy`, the one model leaves the choice to the CLI.
    pub fn antigravity(binary: impl Into<String>) -> Self {
        let id = ProviderId::new(ANTIGRAVITY_PROVIDER_ID);
        Self {
            id: id.clone(),
            kind: ProviderKind::Antigravity,
            display_name: "Antigravity".to_owned(),
            endpoint: Some(binary.into()),
            models: vec![antigravity_descriptor(
                ANTIGRAVITY_DEFAULT_MODEL,
                "Antigravity (default model)",
            )],
            credential: None,
            input_cost_micros_per_1k: 0,
            output_cost_micros_per_1k: 0,
        }
    }

    pub fn github_copilot(credential: impl Into<CredentialRef>) -> Self {
        Self {
            id: ProviderId::new(GITHUB_COPILOT_PROVIDER_ID),
            kind: ProviderKind::GitHubCopilot,
            display_name: "GitHub Copilot".to_owned(),
            endpoint: Some(GITHUB_COPILOT_API_ENDPOINT.to_owned()),
            models: vec![github_copilot_descriptor()],
            credential: Some(credential.into()),
            input_cost_micros_per_1k: 0,
            output_cost_micros_per_1k: 0,
        }
    }

    /// The Jev decision model, as one provider entry beside the model providers.
    ///
    /// The entry holds the endpoint and the model; nothing reaches it as a chat
    /// model. Its single descriptor exists because the registry refuses an entry
    /// with no models, and it stays out of the model catalog so `models` never
    /// lists a model that cannot answer a chat request.
    ///
    /// The entry is created without a credential because it has to exist before
    /// an operator can store a key for it (`configure_api_key_provider` requires
    /// the provider). A keyless decider is unusable, so it refuses every use
    /// until a key resolves: `ProviderRegistry::decider_available` gates every
    /// Jev surface on exactly that.
    ///
    /// It keeps the OpenAI-compatible kind rather than a decider kind of its own:
    /// `ProviderSummary.kind` is serialized, so a new variant would stop an older
    /// client from decoding the provider list. The reserved id identifies it.
    pub fn decider(source: DeciderSource) -> Self {
        let id = ProviderId::new(DECIDER_PROVIDER_ID);
        Self {
            id: id.clone(),
            kind: ProviderKind::OpenAiCompatible,
            display_name: DECIDER_DISPLAY_NAME.to_owned(),
            endpoint: Some(source.endpoint().to_owned()),
            models: vec![ModelDescriptor {
                id: ModelId::new(source.model()),
                provider: id,
                display_name: "Jev decision model".to_owned(),
                context_window: None,
                max_input_tokens: None,
                max_output_tokens: None,
                capabilities: ModelCapabilities {
                    streaming: false,
                    tool_calling: false,
                    vision: false,
                    json_mode: true,
                },
            }],
            credential: None,
            input_cost_micros_per_1k: 0,
            output_cost_micros_per_1k: 0,
        }
    }

    /// Whether this entry is the Jev decision model rather than a chat provider.
    pub fn is_decider(&self) -> bool {
        self.id.as_str() == DECIDER_PROVIDER_ID
    }

    pub fn with_pricing(
        mut self,
        input_cost_micros_per_1k: u64,
        output_cost_micros_per_1k: u64,
    ) -> Self {
        self.input_cost_micros_per_1k = input_cost_micros_per_1k;
        self.output_cost_micros_per_1k = output_cost_micros_per_1k;
        self
    }
}

/// Input context windows declared for the OpenAI model families the catalog
/// accepts (`openai_model_supported` in `crates/loom-providers/src/github.rs`).
///
/// OpenAI model discovery cannot supply these: `api.openai.com` publishes no
/// window, and `discovered_context_window` only reads Copilot's
/// `capabilities.limits` or a `context_length` field. Without a declaration a
/// hosted OpenAI run budgets with the unknown-model fallback instead of the
/// real window, which forces compaction on every large tool result.
///
/// Names match exactly or with a versioned suffix (`gpt-4.1-2025-04-14`). An
/// exact name wins over a family prefix, and a versioned suffix inherits the
/// longest matching name, so `gpt-4.1-mini-2025-04-14` resolves to the mini
/// window rather than the family window. A discovered window or a
/// client-supplied `context_options.context_window` takes precedence over this
/// table. The `gpt-6` value is a conservative floor consistent with the Copilot
/// descriptor for the same families.
pub fn declared_context_window(model: &str) -> Option<u32> {
    declared_context_window_entry(model).map(|(_, window)| window)
}

/// The declared entry `model` resolves to, so the exact-name and longest-prefix
/// rules can be asserted directly instead of through coincident window values.
fn declared_context_window_entry(model: &str) -> Option<(&'static str, u32)> {
    if let Some(entry) = DECLARED_CONTEXT_WINDOWS
        .iter()
        .find(|(name, _)| model == *name)
    {
        return Some(*entry);
    }
    DECLARED_CONTEXT_WINDOWS
        .iter()
        .filter(|(name, _)| {
            model
                .strip_prefix(*name)
                .is_some_and(|suffix| suffix.starts_with('-'))
        })
        .max_by_key(|(name, _)| name.len())
        .copied()
}

const DECLARED_CONTEXT_WINDOWS: &[(&str, u32)] = &[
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
];

pub fn github_copilot_descriptor() -> ModelDescriptor {
    ModelDescriptor {
        id: ModelId::new(GITHUB_COPILOT_DEFAULT_MODEL),
        provider: ProviderId::new(GITHUB_COPILOT_PROVIDER_ID),
        display_name: "GitHub Copilot GPT-6 Luna".to_owned(),
        context_window: Some(128_000),
        max_input_tokens: Some(8_192),
        max_output_tokens: Some(4_096),
        capabilities: ModelCapabilities {
            streaming: false,
            tool_calling: true,
            vision: true,
            json_mode: true,
        },
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct ProviderUsageKey {
    pub provider: ProviderId,
    pub model: ModelId,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageLedger {
    #[serde(with = "usage_aggregate_entries")]
    pub aggregates: BTreeMap<ProviderUsageKey, ProviderUsageSummary>,
}

mod usage_aggregate_entries {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{ProviderUsageKey, ProviderUsageSummary};

    pub fn serialize<S>(
        aggregates: &BTreeMap<ProviderUsageKey, ProviderUsageSummary>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        aggregates.iter().collect::<Vec<_>>().serialize(serializer)
    }

    pub fn deserialize<'de, D>(
        deserializer: D,
    ) -> Result<BTreeMap<ProviderUsageKey, ProviderUsageSummary>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let entries = Vec::<(ProviderUsageKey, ProviderUsageSummary)>::deserialize(deserializer)?;
        Ok(entries.into_iter().collect())
    }
}

impl UsageLedger {
    pub fn record(
        &mut self,
        provider: ProviderId,
        model: ModelId,
        usage: TokenUsage,
        cost_micros: u64,
    ) {
        let summary = self
            .aggregates
            .entry(ProviderUsageKey { provider, model })
            .or_default();
        summary.requests = summary.requests.saturating_add(1);
        summary.input_tokens = summary.input_tokens.saturating_add(usage.input_tokens);
        summary.output_tokens = summary.output_tokens.saturating_add(usage.output_tokens);
        summary.cached_input_tokens = summary
            .cached_input_tokens
            .saturating_add(usage.cached_input_tokens);
        summary.cost_micros = summary.cost_micros.saturating_add(cost_micros);
    }

    pub fn summary(
        &self,
        provider: Option<&ProviderId>,
        model: Option<&ModelId>,
    ) -> ProviderUsageSummary {
        let selection = model.and_then(ModelId::provider_model);
        let raw = selection.as_ref().map(|(_, raw)| raw).or(model);
        self.aggregates
            .iter()
            .filter(|(key, _)| {
                provider.is_none_or(|provider| &key.provider == provider)
                    && selection
                        .as_ref()
                        .is_none_or(|(provider, _)| &key.provider == provider)
                    && raw.is_none_or(|model| &key.model == model)
            })
            .fold(
                ProviderUsageSummary::default(),
                |mut total, (_, summary)| {
                    total.requests = total.requests.saturating_add(summary.requests);
                    total.input_tokens = total.input_tokens.saturating_add(summary.input_tokens);
                    total.output_tokens = total.output_tokens.saturating_add(summary.output_tokens);
                    total.cached_input_tokens = total
                        .cached_input_tokens
                        .saturating_add(summary.cached_input_tokens);
                    total.cost_micros = total.cost_micros.saturating_add(summary.cost_micros);
                    total
                },
            )
    }

    pub fn session_usage(&self) -> UsageSnapshot {
        let summary = self.summary(None, None);
        let mut usage = UsageSnapshot::default();
        usage.add_tokens(
            summary.input_tokens,
            summary.output_tokens,
            summary.cached_input_tokens,
        );
        usage.add_cost_micros(summary.cost_micros);
        usage
    }
}

pub fn deterministic_descriptor() -> ModelDescriptor {
    ModelDescriptor {
        id: ModelId::new("deterministic/demo"),
        provider: ProviderId::new("deterministic"),
        display_name: "Deterministic M1 demo".to_owned(),
        context_window: Some(16_384),
        max_input_tokens: None,
        max_output_tokens: None,
        capabilities: ModelCapabilities {
            streaming: true,
            tool_calling: true,
            vision: false,
            json_mode: true,
        },
    }
}

/// An Antigravity model as Loom offers it. `agy` runs its own tools, so Loom
/// offers it none, and it keeps its own context.
pub fn antigravity_descriptor(id: &str, display_name: &str) -> ModelDescriptor {
    ModelDescriptor {
        id: ModelId::new(id),
        provider: ProviderId::new(ANTIGRAVITY_PROVIDER_ID),
        display_name: display_name.to_owned(),
        context_window: Some(1_000_000),
        max_input_tokens: None,
        max_output_tokens: None,
        capabilities: ModelCapabilities {
            streaming: true,
            tool_calling: false,
            vision: false,
            json_mode: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DECLARED_CONTEXT_WINDOWS, DeciderSource, OPENCODE_DECIDER_ENDPOINT, OPENCODE_DECIDER_MODEL,
        ProviderConfig, TYPESAFE_DECIDER_ENDPOINT, TYPESAFE_DECIDER_MODEL,
        declared_context_window_entry,
    };

    #[test]
    fn each_decider_source_reports_its_host_and_model() {
        assert_eq!(
            DeciderSource::OpenCode.endpoint(),
            OPENCODE_DECIDER_ENDPOINT
        );
        assert_eq!(DeciderSource::OpenCode.model(), OPENCODE_DECIDER_MODEL);
        assert_eq!(
            DeciderSource::TypeSafe.endpoint(),
            TYPESAFE_DECIDER_ENDPOINT
        );
        assert_eq!(DeciderSource::TypeSafe.model(), TYPESAFE_DECIDER_MODEL);
    }

    #[test]
    fn a_decider_entry_is_a_keyless_offer_that_no_run_can_select() {
        let config = ProviderConfig::decider(DeciderSource::TypeSafe);

        assert!(config.is_decider());
        assert_eq!(config.endpoint.as_deref(), Some(TYPESAFE_DECIDER_ENDPOINT));
        assert_eq!(config.models.len(), 1);
        assert_eq!(config.models[0].id.as_str(), TYPESAFE_DECIDER_MODEL);
        assert_eq!(config.credential, None);
        assert!(config.models[0].capabilities.json_mode);
        assert!(!config.models[0].capabilities.tool_calling);
    }

    #[test]
    fn a_variant_entry_is_not_shadowed_by_its_family_prefix() {
        // Every current variant shares its family window, so the resolution rule
        // is asserted against the matched name rather than the window value.
        assert_eq!(
            declared_context_window_entry("gpt-4.1-mini").map(|(name, _)| name),
            Some("gpt-4.1-mini")
        );
        assert_eq!(
            declared_context_window_entry("gpt-4.1-mini-2025-04-14").map(|(name, _)| name),
            Some("gpt-4.1-mini")
        );
        assert_eq!(
            declared_context_window_entry("gpt-4.1-2025-04-14").map(|(name, _)| name),
            Some("gpt-4.1")
        );
        assert_eq!(
            declared_context_window_entry("o3-mini-2025-01-31").map(|(name, _)| name),
            Some("o3-mini")
        );
        assert!(declared_context_window_entry("gpt-7-preview").is_none());
    }

    #[test]
    fn declared_names_are_unique() {
        // A duplicate name would make the table's order decide the window.
        let mut names = DECLARED_CONTEXT_WINDOWS
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>();
        let total = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), total);
    }
}
